//! Signed vouch statements between paired machines.
//!
//! One machine the owner paired may tell another machine she paired (both
//! machines sign under the host identity key the other pinned at pairing)
//! that a browser key holds full host-level trust here. Only the four core
//! owner capabilities `paired_tools_allowed` tests (history read, session
//! write, session start, session reopen) are vouched for; narrower access
//! (Invite to type, per-session grants) is never vouched. The receiver
//! enrols the exact key bytes carried in the statement and records the
//! sending host as the approver, so cascading removal of the pairing
//! (unpair) also removes the vouched key here.
//!
//! The server and the relay are untrusted. Each statement binds its
//! sender, its intended receiver, the exact key bytes, a monotone sender
//! sequence and a short-lived window. A statement that does not verify
//! against the pinned pairing public key, is addressed to another host,
//! names an older sender sequence, or whose window has closed, is dropped
//! before any local effect runs. A withdrawal replays as a no-op.
//!
//! The outbox persists per-recipient delivery, and the receiver applies a
//! vouch and its sequence watermark in one authorization transaction.

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::signature;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::super::browser_pairing::enrollment_label;
use super::envelope::{key_id, Alg, Cap};
use super::store::{now_secs, Grant, Kind, PairedMachine, Store, ANY_SESSION};

/// Domain prefix. A statement is signed over `VOUCH_DOMAIN || payload`.
pub const VOUCH_DOMAIN: &[u8] = b"conversations-vouch/v1\n";

/// Longest accepted decoded payload. A vouch is small by construction;
/// bound the receiver's allocation against a malicious sender.
pub const MAX_PAYLOAD_BYTES: usize = 4096;

/// Longest accepted signed lifetime (`exp - iat`). Statements expire so
/// that a relay cannot replay one indefinitely after it has been withdrawn.
pub const MAX_LIFETIME_SECS: i64 = 60 * 60;

/// Clock skew the receiver tolerates on `iat`.
pub const SKEW_SECS: i64 = 120;

/// Per-statement nonce, raw byte count.
pub const NONCE_BYTES: usize = 16;

/// The grant set a vouched browser key receives here, host-wide.
///
/// These four are the restrictive interpretation of "host-level trust"
/// [`paired_tools_allowed`] already tests for every session writer, and
/// the smallest set that still satisfies the behaviour the brief asks
/// for ("reading history, typing, starting and reopening sessions").
/// Powers outside this set (`passkey.manage`, `browser_trust.manage`,
/// settings writes) are never vouched for by a paired machine: a wider
/// grant requires local approval here.
pub const VOUCHED_CAPS: [Cap; 4] = [
    Cap::HistoryRead,
    Cap::SessionWrite,
    Cap::SessionStart,
    Cap::SessionReopen,
];

/// What a vouch statement is asking the receiver to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VouchOp {
    /// Enrol the carried key with host-level trust here. Idempotent.
    Grant,
    /// End the approval the sender previously vouched for. Independent
    /// local approvals of the same key survive. Idempotent.
    Withdraw,
}

/// The payload bytes a sender signs and a receiver parses after the
/// signature check succeeds. Unknown fields are refused: a future
/// extension lifts the protocol version instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VouchStatement {
    /// Protocol version. Only `1` is accepted here.
    pub v: u8,
    /// Literal `"vouch"`, so an unrelated statement under the same key
    /// cannot be mistaken for one.
    pub typ: String,
    /// `grant` or `withdraw`.
    pub op: VouchOp,
    /// Sending host identity id. The receiver must have pinned this host
    /// at pairing and the pairing must be current at admission.
    pub from: String,
    /// Receiving host identity id. The receiver checks this equals its
    /// own `host_id` and rejects statements aimed at another host.
    pub to: String,
    /// Per-sender monotone counter. The receiver rejects a statement
    /// whose `seq` does not exceed the highest it has already applied
    /// from this sender.
    pub seq: u64,
    /// Random 128-bit nonce, base64url (unpadded). Rejects a statement
    /// without one so a sender cannot accidentally emit two identical
    /// payloads with the same `seq`.
    pub nonce: String,
    /// Issued-at, unix seconds. Signed, bounded by `SKEW_SECS`.
    pub iat: i64,
    /// Not-after, unix seconds. Signed, bounded by `MAX_LIFETIME_SECS`.
    pub exp: i64,
    /// Public-key algorithm of the vouched browser key (`es256` or
    /// `ed25519`).
    pub key_alg: String,
    /// Browser public key, base64url (unpadded). Exact bytes are enrolled.
    pub key: String,
    /// Display label for the key, ≤ 64 characters after the receiver
    /// cleans it. Advisory only; never used for identity.
    pub label: String,
}

impl VouchStatement {
    /// Canonical signed bytes: `VOUCH_DOMAIN || serde_json(payload)`. The
    /// server and relay only forward `(payload, sig)`; what travels is
    /// the exact bytes the signer produced, so there is no later
    /// canonicalization step.
    pub fn signing_bytes(payload: &[u8]) -> Vec<u8> {
        let mut message = VOUCH_DOMAIN.to_vec();
        message.extend_from_slice(payload);
        message
    }
}

/// A verified vouch: the payload parsed to a statement and the exact
/// payload bytes the sender signed.
#[derive(Debug, Clone)]
pub struct Verified {
    pub statement: VouchStatement,
    /// The exact bytes the sender signed. Kept here so stage 3's
    /// withdrawal re-signing can quote them in diagnostics; the
    /// receive-side effect reads from `statement` and `key_bytes`.
    #[allow(dead_code)]
    pub payload: Vec<u8>,
    /// The raw browser public key bytes, decoded once at verification.
    pub key_bytes: Vec<u8>,
    /// The vouched browser key's credential id (SHA-256 of the public
    /// key), computed by the receiver rather than taken from the signer.
    pub cred_id: String,
}

/// Why a vouch was refused. A refusal before the local effect runs is
/// the firewall point: nothing on the receiver's local state changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    Malformed(String),
    BadSignature,
    UnknownVersion,
    WrongAudience,
    WrongSender,
    PairingAbsent,
    StaleSequence,
    Expired,
    NotYetValid,
    InvalidLifetime,
    InvalidKey,
    InvalidLabel,
    Refused,
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reject::Malformed(detail) => write!(f, "malformed vouch: {detail}"),
            Reject::BadSignature => f.write_str("vouch signature does not verify"),
            Reject::UnknownVersion => f.write_str("vouch version is not understood"),
            Reject::WrongAudience => f.write_str("vouch is addressed to another host"),
            Reject::WrongSender => f.write_str("vouch names a different sending host"),
            Reject::PairingAbsent => f.write_str("sending machine is not paired here"),
            Reject::StaleSequence => f.write_str("vouch sequence is not newer than the last one"),
            Reject::Expired => f.write_str("vouch has expired"),
            Reject::NotYetValid => f.write_str("vouch is not yet valid"),
            Reject::InvalidLifetime => f.write_str("vouch lifetime is out of range"),
            Reject::InvalidKey => f.write_str("vouch names an invalid browser key"),
            Reject::InvalidLabel => f.write_str("vouch label is empty or oversized"),
            Reject::Refused => f.write_str("vouched key was permanently refused here"),
        }
    }
}

impl std::error::Error for Reject {}

fn valid_browser_point(public: &[u8]) -> bool {
    Alg::Es256.valid_public_key(public) && p256::PublicKey::from_sec1_bytes(public).is_ok()
}

/// Verify the Ed25519 signature on `payload` against the sending host's
/// pinned identity key, then parse the payload and check its invariants
/// against `receiver_host_id` and `now`. Signature-first: the parser
/// never sees attacker bytes until the signature matches.
pub fn verify(
    payload: &[u8],
    sig: &[u8],
    pairing: &PairedMachine,
    receiver_host_id: &str,
    now: i64,
) -> std::result::Result<Verified, Reject> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(Reject::Malformed("payload too large".into()));
    }
    if sig.len() != 64 {
        return Err(Reject::Malformed("signature is not 64 bytes".into()));
    }
    let message = VouchStatement::signing_bytes(payload);
    signature::UnparsedPublicKey::new(&signature::ED25519, &pairing.host_key)
        .verify(&message, sig)
        .map_err(|_| Reject::BadSignature)?;
    let mut de = serde_json::Deserializer::from_slice(payload);
    let statement: VouchStatement = match serde::Deserialize::deserialize(&mut de) {
        Ok(statement) => statement,
        Err(error) => return Err(Reject::Malformed(error.to_string())),
    };
    de.end()
        .map_err(|error| Reject::Malformed(format!("trailing bytes: {error}")))?;
    if statement.v != 1 {
        return Err(Reject::UnknownVersion);
    }
    if statement.typ != "vouch" {
        return Err(Reject::Malformed("typ must be vouch".into()));
    }
    if statement.to != receiver_host_id {
        return Err(Reject::WrongAudience);
    }
    if statement.from != pairing.host_id {
        return Err(Reject::WrongSender);
    }
    if statement.exp <= statement.iat {
        return Err(Reject::InvalidLifetime);
    }
    if statement.exp.saturating_sub(statement.iat) > MAX_LIFETIME_SECS {
        return Err(Reject::InvalidLifetime);
    }
    if statement.iat > now + SKEW_SECS {
        return Err(Reject::NotYetValid);
    }
    if statement.exp <= now {
        return Err(Reject::Expired);
    }
    let nonce = B64
        .decode(statement.nonce.as_bytes())
        .map_err(|_| Reject::Malformed("nonce not base64url".into()))?;
    if nonce.len() != NONCE_BYTES {
        return Err(Reject::Malformed("nonce wrong length".into()));
    }
    let alg = Alg::parse(&statement.key_alg).ok_or(Reject::InvalidKey)?;
    if alg != Alg::Es256 {
        return Err(Reject::InvalidKey);
    }
    let key_bytes = B64
        .decode(statement.key.as_bytes())
        .map_err(|_| Reject::InvalidKey)?;
    if !valid_browser_point(&key_bytes) {
        return Err(Reject::InvalidKey);
    }
    let cleaned = enrollment_label(&statement.label);
    if cleaned != statement.label {
        // Signers must submit the already-cleaned label so a receiver's
        // cleaner cannot be used to launder a different-looking label.
        return Err(Reject::InvalidLabel);
    }
    let cred_id = key_id(&key_bytes);
    Ok(Verified {
        statement,
        payload: payload.to_vec(),
        key_bytes,
        cred_id,
    })
}

/// Lineage approver node for a paired-machine vouch. Unique per sender;
/// recognised by [`Store::revoke_tree`] through the existing
/// `pairing:{host_id}` edge, so cascading an unpair also cascades the
/// vouched keys the unpaired machine approved here.
pub(super) fn approver_node(sender_host_id: &str) -> String {
    format!("pairing:{sender_host_id}")
}

/// What applying a verified vouch changed on the receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum Applied {
    /// A new (sender, key) pair was enrolled: fresh credential or a new
    /// approval link to an existing credential.
    Enrolled { cred_id: String },
    /// A duplicate of the latest applied (sender, key) pair. No change.
    AlreadyApplied { cred_id: String },
    /// A `withdraw` statement removed what this sender previously
    /// vouched for. A simultaneous independent local approval remains.
    Withdrawn { cred_id: String, removed: bool },
    /// This sender already withdrew the key; the replay was a no-op.
    AlreadyWithdrawn { cred_id: String },
}

impl Store {
    /// Verify `(payload, sig)` against `pairing` and apply the vouch on
    /// this host atomically. The caller is the receive-side wire handler
    /// Test entry point for applying the inner statement without a channel.
    #[cfg(test)]
    pub fn apply_vouch(
        &mut self,
        payload: &[u8],
        sig: &[u8],
        pairing: &PairedMachine,
        now: i64,
    ) -> Result<std::result::Result<Applied, Reject>> {
        self.apply_admitted_vouch(payload, sig, pairing, now, None)
    }

    pub fn apply_admitted_vouch(
        &mut self,
        payload: &[u8],
        sig: &[u8],
        pairing: &PairedMachine,
        now: i64,
        authority: Option<&super::envelope::Verified>,
    ) -> Result<std::result::Result<Applied, Reject>> {
        let host_id = self.host_id()?;
        let verified = match verify(payload, sig, pairing, &host_id, now) {
            Ok(verified) => verified,
            Err(reject) => return Ok(Err(reject)),
        };
        if pairing.host_id == host_id {
            return Ok(Err(Reject::WrongSender));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Re-read pairing state under the write lock so an unpair that
        // committed between account_machines() and here cannot sneak an
        // acceptance past the gate.
        let still_paired: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM paired_machines WHERE host_id=?1 AND host_key=?2 AND agent_kid=?3 AND unpaired_at IS NULL)",
            params![pairing.host_id, pairing.host_key, pairing.agent_kid],
            |r| r.get(0),
        )?;
        if !still_paired {
            tx.rollback()?;
            return Ok(Err(Reject::PairingAbsent));
        }
        let now = if authority.is_some() { now_secs() } else { now };
        if verified.statement.exp <= now {
            return Ok(Err(Reject::Expired));
        }
        if let Some(op) = authority {
            ensure!(
                op.dlg.is_none()
                    && op.kid == pairing.agent_kid
                    && super::store::same_authority(&tx, op, now)?,
                "vouch authority changed"
            );
        }
        // Per-sender monotone seq, inside the same transaction as the
        // enrol/withdraw so a crash cannot leave a seq advanced without
        // its effect, nor an effect applied twice under one seq.
        let last_seq: Option<i64> = tx
            .query_row(
                "SELECT last_seq FROM vouch_rx_seq WHERE source_host_id=?1",
                params![pairing.host_id],
                |r| r.get(0),
            )
            .optional()?;
        let incoming = match i64::try_from(verified.statement.seq) {
            Ok(value) => value,
            Err(_) => {
                tx.rollback()?;
                return Ok(Err(Reject::Malformed("sequence out of range".into())));
            }
        };
        if let Some(previous) = last_seq {
            if incoming <= previous {
                tx.rollback()?;
                return Ok(Err(Reject::StaleSequence));
            }
        }
        // Permanently refused keys stay refused across restarts and
        // across the sender's retransmissions.
        let refused: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM refused_browser_keys WHERE kid=?1)",
            [&verified.cred_id],
            |r| r.get(0),
        )?;
        let outcome = if refused && verified.statement.op == VouchOp::Grant {
            Err(Reject::Refused)
        } else {
            Ok(match verified.statement.op {
                VouchOp::Grant => apply_grant(&tx, &verified, pairing, now)?,
                VouchOp::Withdraw => apply_withdraw(&tx, &verified, pairing, now)?,
            })
        };
        tx.execute(
            "INSERT INTO vouch_rx_seq(source_host_id,last_seq) VALUES(?1,?2)
             ON CONFLICT(source_host_id) DO UPDATE SET last_seq=excluded.last_seq",
            params![pairing.host_id, incoming],
        )?;
        tx.commit()?;
        Ok(outcome)
    }

    /// The highest sender sequence this host has applied from each
    /// paired sender. Used by tests and by the stage-3 diagnostics.
    #[allow(dead_code)]
    pub fn last_vouch_seq(&self, source_host_id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT last_seq FROM vouch_rx_seq WHERE source_host_id=?1",
                params![source_host_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Every browser key held locally on THIS host that may be vouched
    /// for to a paired machine, together with the bytes a sender needs
    /// to build the statement. The restrictive filter: owner-kind raw
    /// key (not a passkey), es256 or ed25519, currently unrevoked, with
    /// every cap in [`VOUCHED_CAPS`] held unrevoked host-wide, and whose
    /// own approver is not another sender's `pairing:*` edge (so a key a
    /// paired machine vouched for here is never re-vouched onward). The
    /// restriction is point 10 of the security rule.
    #[cfg(test)]
    fn vouchable_browser_keys(&self) -> Result<Vec<VouchableKey>> {
        vouchable_browser_keys(&self.conn, None)
    }
}

fn vouchable_browser_keys(
    conn: &rusqlite::Connection,
    kid: Option<&str>,
) -> Result<Vec<VouchableKey>> {
    let mut stmt = conn.prepare(
        "SELECT cred_id, alg, public_key, label FROM credentials
         WHERE kind='owner' AND auth='raw_key' AND alg='es256' AND revoked_at IS NULL
           AND (approver IS NULL OR approver NOT LIKE 'pairing:%')
           AND (?1 IS NULL OR cred_id=?1)
         ORDER BY cred_id",
    )?;
    let rows = stmt.query_map([kid], |row| {
        Ok(VouchableKey {
            cred_id: row.get(0)?,
            alg: row.get(1)?,
            public_key: row.get(2)?,
            label: row.get(3)?,
        })
    })?;
    let mut keys = Vec::new();
    for row in rows {
        let row = row?;
        if !valid_browser_point(&row.public_key) {
            continue;
        }
        let mut current = true;
        for cap in VOUCHED_CAPS {
            let Ok(epoch) =
                super::store::current_grant(conn, &row.cred_id, cap, None, false, None)?
            else {
                current = false;
                break;
            };
            let independent: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM grants g
                 WHERE g.cred_id=?1 AND g.session_id='*' AND g.cap=?2
                   AND COALESCE(g.epoch,0)=?3 AND g.revoked_at IS NULL
                   AND (g.approver IS NULL OR g.approver NOT LIKE 'pairing:%'))",
                params![row.cred_id, cap.as_str(), epoch],
                |row| row.get(0),
            )?;
            current &= independent;
        }
        if current {
            keys.push(row);
        }
    }
    Ok(keys)
}

fn next_vouch_tx_seq(tx: &rusqlite::Transaction<'_>, target: &str) -> Result<i64> {
    Ok(tx.query_row(
        "INSERT INTO vouch_tx_seq(target_host_id,last_seq) VALUES(?1,1)
         ON CONFLICT(target_host_id) DO UPDATE SET last_seq=last_seq+1
         RETURNING last_seq",
        [target],
        |row| row.get(0),
    )?)
}

pub(super) fn queue_grants(
    tx: &rusqlite::Transaction<'_>,
    kid: Option<&str>,
    target: Option<&str>,
    now: i64,
) -> Result<()> {
    let mut peers = tx.prepare("SELECT host_id FROM paired_machines WHERE unpaired_at IS NULL AND (?1 IS NULL OR host_id=?1)")?;
    let peers = peers
        .query_map([target], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if peers.is_empty() {
        return Ok(());
    }
    for key in vouchable_browser_keys(tx, kid)? {
        for peer in &peers {
            let pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM vouch_outbox WHERE target_host_id=?1 AND cred_id=?2 AND delivered_at IS NULL)",
                params![peer, key.cred_id],
                |row| row.get(0),
            )?;
            if pending {
                continue;
            }
            let seq = next_vouch_tx_seq(tx, peer)?;
            let (_, payload, signature) = build_statement(
                tx,
                peer,
                VouchOp::Grant,
                &key.cred_id,
                &key.public_key,
                &key.alg,
                &enrollment_label(&key.label),
                seq,
                now,
            )?;
            tx.execute(
                "INSERT INTO vouch_outbox(target_host_id,cred_id,op,seq,statement,signature,queued_at)
                 VALUES(?1,?2,'grant',?3,?4,?5,?6)
                 ON CONFLICT(target_host_id,cred_id) DO UPDATE SET op=excluded.op,seq=excluded.seq,
                    statement=excluded.statement,signature=excluded.signature,queued_at=excluded.queued_at,
                    attempts=0,last_attempt_at=NULL,last_error=NULL,delivered_at=NULL",
                params![peer, key.cred_id, seq, payload, signature, now],
            )?;
        }
    }
    Ok(())
}

/// A grant that may have crossed the wire stays recorded until a withdrawal
/// is acknowledged. Revocation updates the durable queue in the same transaction.
pub(super) fn queue_withdrawals(tx: &rusqlite::Transaction<'_>, now: i64) -> Result<()> {
    let mut rows = tx.prepare(
        "SELECT o.target_host_id,c.cred_id,c.public_key,c.alg,c.label FROM vouch_outbox o
         JOIN paired_machines p ON p.host_id=o.target_host_id AND p.unpaired_at IS NULL
         JOIN credentials c USING(cred_id) WHERE o.op='grant'",
    )?;
    let rows = rows
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (peer, kid, key, alg, label) in rows {
        if !vouchable_browser_keys(tx, Some(&kid))?.is_empty() {
            continue;
        }
        let seq = next_vouch_tx_seq(tx, &peer)?;
        let (_, payload, signature) = build_statement(
            tx,
            &peer,
            VouchOp::Withdraw,
            &kid,
            &key,
            &alg,
            &enrollment_label(&label),
            seq,
            now,
        )?;
        tx.execute(
            "UPDATE vouch_outbox SET op='withdraw',seq=?3,statement=?4,signature=?5,queued_at=?6,
                attempts=0,last_attempt_at=NULL,last_error=NULL,delivered_at=NULL
             WHERE target_host_id=?1 AND cred_id=?2",
            params![peer, kid, seq, payload, signature, now],
        )?;
    }
    Ok(())
}

impl Store {
    /// Permit the next fresh signed vouch for an exact key the owner
    /// previously refused locally. Existing access stays revoked here.
    pub fn allow_future_vouches(&mut self, kid: &str) -> Result<bool> {
        ensure!(super::envelope::valid_key_id(kid), "invalid credential id");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cleared = tx.execute(
            "DELETE FROM refused_browser_keys WHERE kid=?1 AND EXISTS(
                SELECT 1 FROM vouched_browser_keys WHERE cred_id=?1)",
            [kid],
        )? != 0;
        if cleared {
            tx.execute(
                "INSERT OR IGNORE INTO vouch_reapproval(cred_id) VALUES(?1)",
                [kid],
            )?;
        }
        tx.commit()?;
        Ok(cleared)
    }

    pub fn resync_vouch_grants(&mut self, target: Option<&str>, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        queue_grants(&tx, None, target, now)?;
        tx.commit()?;
        Ok(())
    }

    pub fn refresh_vouch_queue(&mut self, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        queue_withdrawals(&tx, now)?;
        let expired = {
            let mut rows = tx.prepare(
                "SELECT target_host_id,statement FROM vouch_outbox WHERE delivered_at IS NULL AND queued_at<=?1",
            )?;
            let found = rows
                .query_map([now - MAX_LIFETIME_SECS / 2], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            found
        };
        for (target, payload) in expired {
            let previous: VouchStatement = serde_json::from_slice(&payload)?;
            let key = B64.decode(&previous.key)?;
            let kid = key_id(&key);
            let seq = i64::try_from(previous.seq)?;
            let (_, payload, signature) = build_statement(
                &tx,
                &target,
                previous.op,
                &kid,
                &key,
                &previous.key_alg,
                &previous.label,
                seq,
                now,
            )?;
            tx.execute(
                "UPDATE vouch_outbox SET statement=?4,signature=?5,queued_at=?6
                 WHERE target_host_id=?1 AND cred_id=?2 AND seq=?3 AND delivered_at IS NULL",
                params![target, kid, seq, payload, signature, now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn with_current_vouch<R>(
        &self,
        target: &str,
        host_key: &[u8],
        payload: &[u8],
        signature: &[u8],
        effect: impl FnOnce() -> Result<R>,
    ) -> Result<R> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        ensure!(
            self.paired_machine(target)?
                .is_some_and(|peer| peer.host_key == host_key),
            "machine pairing changed during vouch"
        );
        let current: Option<(String, String)> = tx.query_row(
            "SELECT cred_id,op FROM vouch_outbox WHERE target_host_id=?1 AND statement=?2 AND signature=?3 AND delivered_at IS NULL",
            params![target, payload, signature],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let (kid, op) = current.context("vouch was superseded")?;
        if op == "grant" {
            ensure!(
                !vouchable_browser_keys(&tx, Some(&kid))?.is_empty(),
                "browser approval changed during vouch"
            );
        }
        let result = effect()?;
        tx.commit()?;
        Ok(result)
    }

    /// Pending rows in receiver sequence order.
    pub fn pending_vouches(&self, target_host_id: &str) -> Result<Vec<PendingVouch>> {
        let mut stmt = self.conn.prepare(
            "SELECT target_host_id, cred_id, op, seq, statement, signature, queued_at, attempts
             FROM vouch_outbox WHERE target_host_id=?1 AND delivered_at IS NULL
             ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![target_host_id], |r| {
            Ok(PendingVouch {
                target_host_id: r.get(0)?,
                cred_id: r.get(1)?,
                op: match r.get::<_, String>(2)?.as_str() {
                    "grant" => VouchOp::Grant,
                    "withdraw" => VouchOp::Withdraw,
                    _ => VouchOp::Grant,
                },
                seq: r.get(3)?,
                payload: r.get(4)?,
                signature: r.get(5)?,
                queued_at: r.get(6)?,
                attempts: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Every outbox row across targets, used by the drain loop so it
    /// can iterate currently paired machines without redoing joins.
    pub fn all_pending_vouch_targets(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT target_host_id FROM vouch_outbox WHERE delivered_at IS NULL",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn pending_vouch_withdrawal_count(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM vouch_outbox WHERE op='withdraw' AND delivered_at IS NULL",
            [],
            |row| row.get(0),
        )?)
    }

    /// Apply only the acknowledgment of the exact queued sequence.
    pub fn acknowledge_vouch(&mut self, target: &str, kid: &str, seq: i64, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM vouch_outbox WHERE target_host_id=?1 AND cred_id=?2 AND seq=?3 AND op='withdraw'",
            params![target, kid, seq],
        )?;
        tx.execute(
            "UPDATE vouch_outbox SET delivered_at=?4,last_error=NULL
             WHERE target_host_id=?1 AND cred_id=?2 AND seq=?3 AND op='grant'",
            params![target, kid, seq, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn discard_unsupported_grant(&mut self, target: &str, kid: &str, seq: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM vouch_outbox WHERE target_host_id=?1 AND cred_id=?2 AND seq=?3 AND op='grant'",
            params![target, kid, seq],
        )?;
        Ok(())
    }

    /// Remove rows for a destination that is still unpaired.
    pub fn discard_unpaired_vouches(&mut self, target_host_id: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "DELETE FROM vouch_outbox WHERE target_host_id=?1 AND NOT EXISTS(
                SELECT 1 FROM paired_machines WHERE host_id=?1 AND unpaired_at IS NULL)",
            params![target_host_id],
        )?)
    }

    /// Record a failed delivery attempt against one row (increments
    /// `attempts`, writes a diagnostic message). Keeps the row in the
    /// queue for the next drain pass.
    pub fn record_vouch_attempt(
        &mut self,
        target_host_id: &str,
        cred_id: &str,
        seq: i64,
        now: i64,
        error: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE vouch_outbox SET attempts=attempts+1, last_attempt_at=?3, last_error=?4
             WHERE target_host_id=?1 AND cred_id=?2 AND seq=?5 AND delivered_at IS NULL",
            params![target_host_id, cred_id, now, error, seq],
        )?;
        Ok(())
    }

    /// Every vouched browser key currently applied here, with the sender
    /// that vouched for it. Used by the local keys list (wired in stage
    /// 4).
    #[allow(dead_code)]
    pub fn vouched_browser_keys(&self) -> Result<Vec<VouchedKey>> {
        let mut stmt = self.conn.prepare(
            "SELECT v.cred_id, v.source_host_id, v.label, v.seq, v.applied_at
             FROM vouched_browser_keys v
             WHERE v.withdrawn_at IS NULL
             ORDER BY v.label, v.cred_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(VouchedKey {
                cred_id: r.get(0)?,
                source_host_id: r.get(1)?,
                label: r.get(2)?,
                seq: r.get(3)?,
                applied_at: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

/// One row the receiver kept for a vouched browser key.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VouchedKey {
    pub cred_id: String,
    pub source_host_id: String,
    pub label: String,
    pub seq: i64,
    pub applied_at: i64,
}

/// One locally held browser key the sender is allowed to vouch for to
/// a paired machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VouchableKey {
    pub cred_id: String,
    pub alg: String,
    pub public_key: Vec<u8>,
    pub label: String,
}

/// A pending signed statement. Refreshing its expiry keeps the same sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingVouch {
    pub target_host_id: String,
    pub cred_id: String,
    pub op: VouchOp,
    pub seq: i64,
    pub payload: Vec<u8>,
    pub signature: Vec<u8>,
    pub queued_at: i64,
    pub attempts: i64,
}

#[allow(clippy::too_many_arguments)]
/// Build a signed [`VouchStatement`] for `receiver_host_id` under `op`.
/// The sender's host identity key signs over `VOUCH_DOMAIN || payload`;
/// the receiver verifies the inner signature against the pinned
/// `host_key` of the pairing.
///
/// `seq` is the sender's monotone counter against `receiver_host_id` at
/// the moment of signing; the caller advances it via
/// `next_vouch_tx_seq` inside the same workflow as the
/// outbox write, so a retry reuses the identical signed bytes (and the
/// receiver treats a replay as `StaleSequence` or `AlreadyApplied`).
///
/// A random 128-bit nonce is generated here. The caller supplies a label
/// already normalized by the same rule the receiver checks.
pub fn build_statement(
    conn: &rusqlite::Connection,
    receiver_host_id: &str,
    op: VouchOp,
    cred_id: &str,
    public_key: &[u8],
    public_key_alg: &str,
    label: &str,
    seq: i64,
    now: i64,
) -> Result<(VouchStatement, Vec<u8>, Vec<u8>)> {
    use ring::rand::SecureRandom;
    ensure!(seq >= 1, "sender sequence must be positive");
    let public: Vec<u8> = conn.query_row(
        "SELECT public_key FROM host_identity WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    let sender_host_id = key_id(&public);
    ensure!(
        sender_host_id != receiver_host_id,
        "cannot vouch to this machine itself"
    );
    let alg = Alg::parse(public_key_alg).context("unsupported key algorithm")?;
    ensure!(
        alg == Alg::Es256 && valid_browser_point(public_key),
        "public key does not match {} shape",
        alg.as_str()
    );
    let cleaned = enrollment_label(label);
    ensure!(
        cleaned == label,
        "sender must present the already-cleaned label"
    );
    ensure!(
        key_id(public_key) == cred_id,
        "credential id does not match the public key"
    );
    let mut raw = [0u8; NONCE_BYTES];
    ring::rand::SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| anyhow::anyhow!("random number generator failed"))?;
    let statement = VouchStatement {
        v: 1,
        typ: "vouch".into(),
        op,
        from: sender_host_id,
        to: receiver_host_id.to_owned(),
        seq: u64::try_from(seq).context("sender sequence out of range")?,
        nonce: B64.encode(raw),
        iat: now,
        exp: now
            .checked_add(MAX_LIFETIME_SECS)
            .context("clock out of range")?,
        key_alg: alg.as_str().into(),
        key: B64.encode(public_key),
        label: label.to_owned(),
    };
    let payload =
        serde_json::to_vec(&statement).context("serialising a vouch statement cannot fail")?;
    let message = VouchStatement::signing_bytes(&payload);
    let pkcs8: Vec<u8> =
        conn.query_row("SELECT pkcs8 FROM host_identity WHERE id=1", [], |row| {
            row.get(0)
        })?;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
        .map_err(|_| anyhow::anyhow!("host identity key is unreadable"))?;
    let signature = pair.sign(&message).as_ref().to_vec();
    Ok((statement, payload, signature))
}

/// An explicit local enrollment can coexist with an already-live vouch.
pub(super) fn approve_independently(
    tx: &rusqlite::Transaction<'_>,
    public: &[u8],
    label: &str,
    grants: &[Grant],
    now: i64,
) -> Result<Option<String>> {
    let kid = key_id(public);
    let ceiling: Option<String> = tx
        .query_row(
            "SELECT c.ceiling FROM credentials c WHERE c.cred_id=?1 AND c.public_key=?2
           AND c.kind='owner' AND c.alg='es256' AND c.auth='raw_key' AND c.revoked_at IS NULL
           AND EXISTS(SELECT 1 FROM vouched_browser_keys v JOIN paired_machines p
                ON p.host_id=v.source_host_id AND p.unpaired_at IS NULL WHERE v.cred_id=c.cred_id
                  AND v.withdrawn_at IS NULL AND c.approver='pairing:' || v.source_host_id)",
            params![kid, public],
            |row| row.get(0),
        )
        .optional()?;
    let Some(ceiling) = ceiling else {
        return Ok(None);
    };
    super::store::validate_enrollment(Kind::Owner, label, grants)?;
    let mut caps: std::collections::BTreeSet<&str> = ceiling.split(',').collect();
    caps.extend(grants.iter().map(|grant| grant.cap.as_str()));
    let ceiling = caps.into_iter().collect::<Vec<_>>().join(",");
    tx.execute(
        "UPDATE credentials SET approver=NULL,label=?2,ceiling=?3 WHERE cred_id=?1",
        params![kid, label, ceiling],
    )?;
    for grant in grants.iter().filter(|grant| !grant.ceiling_only) {
        let scope = grant.session.as_deref().unwrap_or(ANY_SESSION);
        tx.execute(
            "INSERT INTO grants(cred_id,session_id,cap,granted_at,approver)
             VALUES(?1,?2,?3,?4,NULL) ON CONFLICT(cred_id,session_id,cap) DO UPDATE SET
               revoked_at=NULL, approver=NULL,
               granted_at=CASE WHEN grants.revoked_at IS NULL THEN grants.granted_at ELSE excluded.granted_at END",
            params![kid, scope, grant.cap.as_str(), now],
        )?;
        tx.execute(
            "INSERT INTO grant_approvals(cred_id,session_id,cap,epoch,approver)
             SELECT cred_id,session_id,cap,COALESCE(epoch,0),NULL FROM grants
             WHERE cred_id=?1 AND session_id=?2 AND cap=?3",
            params![kid, scope, grant.cap.as_str()],
        )?;
    }
    Ok(Some(kid))
}

fn apply_grant(
    tx: &rusqlite::Transaction<'_>,
    verified: &Verified,
    pairing: &PairedMachine,
    now: i64,
) -> Result<Applied> {
    let approver = approver_node(&pairing.host_id);
    let grants: Vec<Grant> = VOUCHED_CAPS
        .iter()
        .map(|cap| Grant {
            cap: *cap,
            session: None,
            ceiling_only: false,
        })
        .collect();
    let alg =
        Alg::parse(&verified.statement.key_alg).context("algorithm already validated at verify")?;
    let credential_label = verified.statement.label.clone();
    let existing: Option<(bool, bool, bool)> = tx
        .query_row(
            "SELECT kind='owner' AND alg='es256' AND auth='raw_key' AND public_key=?2,
                    revoked_at IS NOT NULL,
                    EXISTS(SELECT 1 FROM vouched_browser_keys v WHERE v.cred_id=c.cred_id
                           AND c.approver='pairing:' || v.source_host_id)
                    OR EXISTS(SELECT 1 FROM vouch_reapproval WHERE cred_id=c.cred_id)
             FROM credentials c WHERE cred_id=?1",
            params![verified.cred_id, verified.key_bytes],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match existing {
        None => {
            Store::insert_credential(
                tx,
                Kind::Owner,
                alg,
                &verified.key_bytes,
                &credential_label,
                &grants,
            )?;
            // Stamp the approver only after insert: a fresh credential
            // is only approved by this sender until someone else adds a
            // separate approval later.
            tx.execute(
                "UPDATE credentials SET approver=?2 WHERE cred_id=?1",
                params![verified.cred_id, approver],
            )?;
            tx.execute(
                "UPDATE grants SET approver=?2 WHERE cred_id=?1",
                params![verified.cred_id, approver],
            )?;
            record_vouched(tx, verified, pairing, now, &approver)?;
            insert_grant_approvals(tx, &verified.cred_id, &approver)?;
            Ok(Applied::Enrolled {
                cred_id: verified.cred_id.clone(),
            })
        }
        Some((matching, revoked, previously_vouched)) => {
            if !matching {
                return Ok(Applied::AlreadyApplied {
                    cred_id: verified.cred_id.clone(),
                });
            }
            // Earlier local revocations remain final. A vouch-only credential
            // may return after an unpair or remote withdrawal, or once the
            // owner explicitly clears their local refusal.
            if revoked {
                if !previously_vouched {
                    return Ok(Applied::AlreadyApplied {
                        cred_id: verified.cred_id.clone(),
                    });
                }
                tx.execute(
                    "UPDATE credentials SET revoked_at=NULL,approver=?2 WHERE cred_id=?1",
                    params![verified.cred_id, approver],
                )?;
                tx.execute(
                    "DELETE FROM vouch_reapproval WHERE cred_id=?1",
                    [&verified.cred_id],
                )?;
            }
            let already_vouched: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM vouched_browser_keys
                     WHERE cred_id=?1 AND source_host_id=?2 AND withdrawn_at IS NULL",
                    params![verified.cred_id, pairing.host_id],
                    |r| r.get(0),
                )
                .optional()?;
            if already_vouched.is_some() {
                // Same sender re-asserting the same key: refresh seq and
                // leave state untouched. The seq counter outside has
                // already advanced.
                return Ok(Applied::AlreadyApplied {
                    cred_id: verified.cred_id.clone(),
                });
            }
            // Record the vouch and add approval rows for every vouched
            // cap the credential already holds. An independent approver
            // keeps its own grant_approvals row; cascading removal of
            // our approver leaves theirs behind.
            record_vouched(tx, verified, pairing, now, &approver)?;
            // Extend grants: the existing credential may hold a subset
            // of the four caps. Add the missing ones with the sender as
            // approver so a later unpair cascades them away.
            for cap in VOUCHED_CAPS {
                tx.execute(
                    "INSERT INTO grants(cred_id, session_id, cap, granted_at, approver)
                     VALUES(?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(cred_id, session_id, cap) DO UPDATE SET revoked_at=NULL,
                       granted_at=excluded.granted_at, approver=excluded.approver
                     WHERE grants.revoked_at IS NOT NULL",
                    params![verified.cred_id, ANY_SESSION, cap.as_str(), now, approver],
                )?;
            }
            insert_grant_approvals(tx, &verified.cred_id, &approver)?;
            Ok(Applied::Enrolled {
                cred_id: verified.cred_id.clone(),
            })
        }
    }
}

fn apply_withdraw(
    tx: &rusqlite::Transaction<'_>,
    verified: &Verified,
    pairing: &PairedMachine,
    now: i64,
) -> Result<Applied> {
    let kid = &verified.cred_id;
    if !remove_vouch(tx, kid, &pairing.host_id, now)? {
        return Ok(Applied::AlreadyWithdrawn {
            cred_id: kid.clone(),
        });
    }
    withdraw_unpaired(tx, now)?;
    queue_withdrawals(tx, now)?;
    let removed = tx.query_row(
        "SELECT revoked_at IS NOT NULL FROM credentials WHERE cred_id=?1",
        [kid],
        |row| row.get(0),
    )?;
    Ok(Applied::Withdrawn {
        cred_id: kid.clone(),
        removed,
    })
}

pub(super) fn withdraw_unpaired(tx: &rusqlite::Transaction<'_>, now: i64) -> Result<()> {
    // A withdrawn credential can itself have approvals. Drain newly
    // unpaired sources without recursively re-entering this cleanup.
    loop {
        let mut rows = tx.prepare(
            "SELECT v.cred_id,v.source_host_id FROM vouched_browser_keys v JOIN paired_machines p
               ON p.host_id=v.source_host_id WHERE v.withdrawn_at IS NULL AND p.unpaired_at IS NOT NULL",
        )?;
        let rows = rows
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for (kid, source) in rows {
            remove_vouch(tx, &kid, &source, now)?;
        }
    }
    tx.execute(
        "DELETE FROM vouch_outbox WHERE target_host_id IN (SELECT host_id FROM paired_machines WHERE unpaired_at IS NOT NULL)",
        [],
    )?;
    Ok(())
}

fn remove_vouch(tx: &rusqlite::Transaction<'_>, kid: &str, source: &str, now: i64) -> Result<bool> {
    let approver = approver_node(source);
    if tx.execute(
        "UPDATE vouched_browser_keys SET withdrawn_at=?3
         WHERE cred_id=?1 AND source_host_id=?2 AND withdrawn_at IS NULL",
        params![kid, source, now],
    )? == 0
    {
        return Ok(false);
    }
    // Remove only the approvals that descend from this sender. The
    // revocation tree's recursive CTE walks `approver=?` edges and
    // cascades through the pairing's lineage, leaving any independent
    // local approval of the same key untouched.
    tx.execute(
        "DELETE FROM grant_approvals WHERE cred_id=?1 AND approver=?2 AND session_id=?3
           AND cap IN (?4,?5,?6,?7)",
        params![
            kid,
            approver,
            ANY_SESSION,
            VOUCHED_CAPS[0].as_str(),
            VOUCHED_CAPS[1].as_str(),
            VOUCHED_CAPS[2].as_str(),
            VOUCHED_CAPS[3].as_str()
        ],
    )?;
    // A grant whose only approver was this sender loses its approver
    // reference. Switch it to a surviving approval; or revoke it when
    // none remain.
    let mut stmt = tx.prepare(
        "SELECT session_id, cap, COALESCE(epoch,0) FROM grants
         WHERE cred_id=?1 AND revoked_at IS NULL AND approver=?2 AND session_id=?3
           AND cap IN (?4,?5,?6,?7)",
    )?;
    let touched: Vec<(String, String, i64)> = stmt
        .query_map(
            params![
                kid,
                approver,
                ANY_SESSION,
                VOUCHED_CAPS[0].as_str(),
                VOUCHED_CAPS[1].as_str(),
                VOUCHED_CAPS[2].as_str(),
                VOUCHED_CAPS[3].as_str()
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let mut revoked = false;
    for (session, cap, epoch) in touched {
        let surviving: Option<Option<String>> = tx
            .query_row(
                "SELECT approver FROM grant_approvals
                 WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND epoch=?4
                 ORDER BY approval_id LIMIT 1",
                params![kid, session, cap, epoch],
                |r| r.get(0),
            )
            .optional()?;
        match surviving {
            Some(approver_opt) => {
                tx.execute(
                    "UPDATE grants SET approver=?5
                     WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND COALESCE(epoch,0)=?4",
                    params![kid, session, cap, epoch, approver_opt],
                )?;
            }
            None => {
                revoked = true;
                tx.execute(
                    "UPDATE grants SET revoked_at=?5
                     WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND COALESCE(epoch,0)=?4",
                    params![kid, session, cap, epoch, now],
                )?;
            }
        }
    }
    let any_live: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE cred_id=?1 AND revoked_at IS NULL)",
        [kid],
        |r| r.get(0),
    )?;
    if !any_live {
        Store::revoke_lineage(tx, kid, now)?;
    } else {
        // Preserve a different vouch source as the credential's parent
        // when it still holds a grant authorized by that pairing.
        tx.execute(
            "UPDATE credentials SET approver=COALESCE(
                (SELECT 'pairing:' || source_host_id FROM vouched_browser_keys v
                 JOIN paired_machines p ON p.host_id=v.source_host_id
                 WHERE v.cred_id=?1 AND v.withdrawn_at IS NULL AND p.unpaired_at IS NULL
                 ORDER BY source_host_id LIMIT 1), approver)
             WHERE cred_id=?1 AND approver=?2",
            params![kid, approver],
        )?;
        if revoked {
            tx.execute(
                "UPDATE session_interactions AS i SET drain_pending=1 WHERE EXISTS(
                   SELECT 1 FROM grants g WHERE g.cred_id=?1 AND g.cred_id=i.kid
                     AND g.cap=i.cap AND g.session_id IN ('*',i.session_id)
                     AND COALESCE(g.epoch,0)=i.epoch AND g.revoked_at IS NOT NULL)",
                [kid],
            )?;
            tx.execute(
                "INSERT INTO channel_generations(cred_id,generation) VALUES(?1,1)
                 ON CONFLICT(cred_id) DO UPDATE SET generation=generation+1",
                [kid],
            )?;
        }
    }
    Ok(true)
}

fn insert_grant_approvals(
    tx: &rusqlite::Transaction<'_>,
    cred_id: &str,
    approver: &str,
) -> Result<()> {
    for cap in VOUCHED_CAPS {
        tx.execute(
            "INSERT INTO grant_approvals(cred_id,session_id,cap,epoch,approver)
             SELECT cred_id,session_id,cap,COALESCE(epoch,0),approver FROM grants g
             WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND revoked_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM grant_approvals a WHERE a.cred_id=g.cred_id
                AND a.session_id=g.session_id AND a.cap=g.cap AND a.epoch=COALESCE(g.epoch,0))",
            params![cred_id, ANY_SESSION, cap.as_str()],
        )?;
        tx.execute(
            "INSERT INTO grant_approvals(cred_id,session_id,cap,epoch,approver)
             SELECT cred_id,session_id,cap,COALESCE(epoch,0),?3 FROM grants
             WHERE cred_id=?1 AND session_id=?2 AND cap=?4 AND revoked_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM grant_approvals a
               WHERE a.cred_id=grants.cred_id AND a.session_id=grants.session_id
                 AND a.cap=grants.cap AND a.epoch=COALESCE(grants.epoch,0) AND a.approver=?3)",
            params![cred_id, ANY_SESSION, approver, cap.as_str()],
        )?;
    }
    Ok(())
}

fn record_vouched(
    tx: &rusqlite::Transaction<'_>,
    verified: &Verified,
    pairing: &PairedMachine,
    now: i64,
    _approver: &str,
) -> Result<()> {
    let seq = i64::try_from(verified.statement.seq)
        .context("sequence already validated to fit i64 at admission")?;
    tx.execute(
        "INSERT INTO vouched_browser_keys(cred_id, source_host_id, label, seq, applied_at, withdrawn_at)
         VALUES(?1, ?2, ?3, ?4, ?5, NULL)
         ON CONFLICT(cred_id, source_host_id) DO UPDATE SET label=excluded.label,
           seq=excluded.seq, applied_at=excluded.applied_at, withdrawn_at=NULL",
        params![
            verified.cred_id,
            pairing.host_id,
            verified.statement.label,
            seq,
            now
        ],
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn sign(
    pair: &ring::signature::Ed25519KeyPair,
    statement: &VouchStatement,
) -> (Vec<u8>, Vec<u8>) {
    let payload = serde_json::to_vec(statement).unwrap();
    let message = VouchStatement::signing_bytes(&payload);
    let sig = pair.sign(&message).as_ref().to_vec();
    (payload, sig)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::local_host::authz::store::{PairedMachine, Store};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use base64::Engine;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn private_dir() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    struct Sender {
        pair: Ed25519KeyPair,
        host_pub: Vec<u8>,
        host_id: String,
        agent_pub: Vec<u8>,
    }

    impl Sender {
        fn new() -> Self {
            let rng = ring::rand::SystemRandom::new();
            let host_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
            let pair = Ed25519KeyPair::from_pkcs8(host_pkcs8.as_ref()).unwrap();
            let host_pub = pair.public_key().as_ref().to_vec();
            let host_id = key_id(&host_pub);
            let agent_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
            let agent_pair = Ed25519KeyPair::from_pkcs8(agent_pkcs8.as_ref()).unwrap();
            let agent_pub = agent_pair.public_key().as_ref().to_vec();
            Self {
                pair,
                host_pub,
                host_id,
                agent_pub,
            }
        }

        fn pin(&self, store: &mut Store, now: i64) -> PairedMachine {
            store
                .pair_machine(&self.host_pub, &self.agent_pub, "sender", now)
                .unwrap();
            store.paired_machine(&self.host_id).unwrap().unwrap()
        }

        fn sign(&self, statement: &VouchStatement) -> (Vec<u8>, Vec<u8>) {
            super::sign(&self.pair, statement)
        }
    }

    fn fresh_browser_key() -> (Vec<u8>, String) {
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let encoded = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, encoded.as_ref(), &rng)
                .unwrap();
        let public = key.public_key().as_ref().to_vec();
        let cred = key_id(&public);
        (public, cred)
    }

    fn random_nonce() -> String {
        let mut raw = [0u8; NONCE_BYTES];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut raw).unwrap();
        B64.encode(raw)
    }

    fn statement(
        sender: &Sender,
        receiver_host_id: &str,
        op: VouchOp,
        key: &[u8],
        seq: u64,
        now: i64,
    ) -> VouchStatement {
        VouchStatement {
            v: 1,
            typ: "vouch".into(),
            op,
            from: sender.host_id.clone(),
            to: receiver_host_id.into(),
            seq,
            nonce: random_nonce(),
            iat: now,
            exp: now + 60,
            key_alg: "es256".into(),
            key: B64.encode(key),
            label: "phone-chrome".into(),
        }
    }

    fn open(dir: &std::path::Path) -> Store {
        Store::open(dir).unwrap()
    }

    #[test]
    fn happy_grant_enrols_with_pairing_approver() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, cred_id) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        let (payload, sig) =
            sender.sign(&statement(&sender, &receiver, VouchOp::Grant, &key, 1, now));
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        if !matches!(outcome, Ok(Applied::Enrolled { .. })) {
            panic!("expected Enrolled, got {outcome:?}");
        }
        let listed = store.vouched_browser_keys().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].cred_id, cred_id);
        assert_eq!(listed[0].source_host_id, sender.host_id);
        // Every vouched cap is held host-wide with approver set to the
        // pairing node, so cascading via unpair revokes them.
        let conn = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
        let approver: String = conn
            .query_row(
                "SELECT approver FROM credentials WHERE cred_id=?1",
                [&cred_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(approver, super::approver_node(&sender.host_id));
        for cap in VOUCHED_CAPS {
            let held: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM grants WHERE cred_id=?1 AND session_id='*' AND cap=?2 AND revoked_at IS NULL",
                    (cred_id.as_str(), cap.as_str()),
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(held, 1, "{} missing", cap.as_str());
        }
    }

    #[test]
    fn signature_tamper_rejected_before_any_effect() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, cred_id) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        let (mut payload, sig) =
            sender.sign(&statement(&sender, &receiver, VouchOp::Grant, &key, 1, now));
        // Flip one byte of the payload after signing.
        let last = payload.len() - 2;
        payload[last] ^= 0x01;
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::BadSignature)));
        assert!(store.vouched_browser_keys().unwrap().is_empty());
        let conn = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM credentials WHERE cred_id=?1",
                [&cred_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn wrong_recipient_rejected() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let (payload, sig) = sender.sign(&statement(
            &sender,
            "some-other-host",
            VouchOp::Grant,
            &key,
            1,
            now,
        ));
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::WrongAudience)));
        assert!(store.vouched_browser_keys().unwrap().is_empty());
    }

    #[test]
    fn expired_statement_rejected() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        let mut stmt = statement(&sender, &receiver, VouchOp::Grant, &key, 1, now - 500);
        stmt.exp = now - 10;
        let (payload, sig) = sender.sign(&stmt);
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::Expired)));
    }

    #[test]
    fn stale_sequence_rejected_and_idempotent_latest_noop() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        let first = statement(&sender, &receiver, VouchOp::Grant, &key, 5, now);
        let (p1, s1) = sender.sign(&first);
        assert!(matches!(
            store.apply_vouch(&p1, &s1, &pairing, now).unwrap(),
            Ok(Applied::Enrolled { .. })
        ));
        // Lower seq from the same sender: drop, and leave state alone.
        let older = statement(&sender, &receiver, VouchOp::Grant, &key, 3, now);
        let (p0, s0) = sender.sign(&older);
        assert!(matches!(
            store.apply_vouch(&p0, &s0, &pairing, now).unwrap(),
            Err(Reject::StaleSequence)
        ));
        // Equal seq from the same sender: also drops.
        let same = statement(&sender, &receiver, VouchOp::Grant, &key, 5, now);
        let (ps, ss) = sender.sign(&same);
        assert!(matches!(
            store.apply_vouch(&ps, &ss, &pairing, now).unwrap(),
            Err(Reject::StaleSequence)
        ));
        // A larger seq re-applying the same (key, sender) is a no-op by
        // state but advances the seq counter.
        let later = statement(&sender, &receiver, VouchOp::Grant, &key, 7, now);
        let (p2, s2) = sender.sign(&later);
        let outcome = store.apply_vouch(&p2, &s2, &pairing, now).unwrap();
        assert!(matches!(outcome, Ok(Applied::AlreadyApplied { .. })));
        assert_eq!(store.last_vouch_seq(&sender.host_id).unwrap(), Some(7));
    }

    #[test]
    fn refused_vouched_key_rejected_even_from_the_signer() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, cred_id) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        store
            .refuse_browser_key(&cred_id, "unknown phone", now - 10)
            .unwrap();
        let (payload, sig) =
            sender.sign(&statement(&sender, &receiver, VouchOp::Grant, &key, 1, now));
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::Refused)));
        assert!(store.vouched_browser_keys().unwrap().is_empty());
    }

    #[test]
    fn unpaired_sender_rejected_even_with_valid_signature() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        // Capture the paired view, THEN unpair, then try to apply a
        // statement signed by the still-authentic identity key.
        let pairing = sender.pin(&mut store, now);
        store.unpair_machine(&sender.host_id, now).unwrap();
        let receiver = store.host_id().unwrap();
        let (payload, sig) =
            sender.sign(&statement(&sender, &receiver, VouchOp::Grant, &key, 1, now));
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::PairingAbsent)));
    }

    #[test]
    fn unknown_version_fails_closed() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        let mut stmt = statement(&sender, &receiver, VouchOp::Grant, &key, 1, now);
        stmt.v = 2;
        let (payload, sig) = sender.sign(&stmt);
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::UnknownVersion)));
    }

    #[test]
    fn unknown_field_fails_closed() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        // Craft the payload by hand to include an extra field. Signing
        // uses the exact bytes, so a strict parser on the receiver
        // rejects it before any effect.
        let stmt = statement(&sender, &receiver, VouchOp::Grant, &key, 1, now);
        let mut json: serde_json::Value =
            serde_json::from_slice(&serde_json::to_vec(&stmt).unwrap()).unwrap();
        json.as_object_mut()
            .unwrap()
            .insert("extra".into(), serde_json::json!("x"));
        let payload = serde_json::to_vec(&json).unwrap();
        let message = VouchStatement::signing_bytes(&payload);
        let sig = sender.pair.sign(&message).as_ref().to_vec();
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Err(Reject::Malformed(_))));
    }

    #[test]
    fn withdraw_ends_lineage_but_independent_local_approval_survives() {
        use crate::commands::local_host::authz::enroll_from_cli;
        use base64::engine::general_purpose::STANDARD;

        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, cred_id) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();

        // Owner also approves the key locally, independently of the
        // vouch. The receiver must keep this access across withdrawal.
        drop(store);
        enroll_from_cli(
            dir.path(),
            "owner",
            "es256",
            &STANDARD.encode(&key),
            "phone-chrome",
            &VOUCHED_CAPS
                .iter()
                .map(|c| c.as_str().to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let mut store = open(dir.path());

        // Then the sender vouches.
        let (p1, s1) = sender.sign(&statement(&sender, &receiver, VouchOp::Grant, &key, 1, now));
        let outcome = store.apply_vouch(&p1, &s1, &pairing, now).unwrap();
        assert!(matches!(outcome, Ok(Applied::Enrolled { .. })));

        // Now withdraw. The grant_approvals row from the sender goes
        // away but the local approval row (approver IS NULL) remains,
        // so the grants stay live.
        let (p2, s2) = sender.sign(&statement(
            &sender,
            &receiver,
            VouchOp::Withdraw,
            &key,
            2,
            now,
        ));
        let outcome = store.apply_vouch(&p2, &s2, &pairing, now).unwrap();
        assert!(matches!(outcome, Ok(Applied::Withdrawn { .. })));

        let conn = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
        let revoked: Option<i64> = conn
            .query_row(
                "SELECT revoked_at FROM credentials WHERE cred_id=?1",
                [&cred_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            revoked.is_none(),
            "independent local approval should survive"
        );
        for cap in VOUCHED_CAPS {
            let live: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM grants WHERE cred_id=?1 AND cap=?2 AND revoked_at IS NULL",
                    (cred_id.as_str(), cap.as_str()),
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(live, 1, "{} should survive", cap.as_str());
        }
    }

    #[test]
    fn withdraw_without_prior_grant_is_noop() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, _) = fresh_browser_key();
        let mut store = open(dir.path());
        let sender = Sender::new();
        let pairing = sender.pin(&mut store, now);
        let receiver = store.host_id().unwrap();
        let (payload, sig) = sender.sign(&statement(
            &sender,
            &receiver,
            VouchOp::Withdraw,
            &key,
            1,
            now,
        ));
        let outcome = store.apply_vouch(&payload, &sig, &pairing, now).unwrap();
        assert!(matches!(outcome, Ok(Applied::AlreadyWithdrawn { .. })));
    }

    // ------------------------------------------------------------------
    // Stage 2: sender-side build + enqueue + no-onward + resync tests
    // ------------------------------------------------------------------

    use crate::commands::local_host::authz::enroll_from_cli;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn queued_grant_rechecks_key_and_pairing_at_the_channel_write() {
        let dir = private_dir();
        let mut store = open(dir.path());
        let peer = Sender::new();
        let now = now_secs();
        let pairing = peer.pin(&mut store, now);
        let (key, kid) = fresh_browser_key();
        let grants: Vec<Grant> = VOUCHED_CAPS
            .iter()
            .map(|cap| Grant::parse(cap.as_str()).unwrap())
            .collect();
        store
            .enroll(Kind::Owner, Alg::Es256, &key, "Phone", &grants)
            .unwrap();
        let row = store.pending_vouches(&peer.host_id).unwrap().pop().unwrap();
        let write = || {
            store.with_current_vouch(
                &pairing.host_id,
                &pairing.host_key,
                &row.payload,
                &row.signature,
                || Ok(()),
            )
        };
        assert!(write().is_ok());
        // Change effective authority after preparing the exact signed row,
        // leaving that row in place to isolate the final eligibility check.
        store
            .conn
            .execute(
                "UPDATE credentials SET revoked_at=?2 WHERE cred_id=?1",
                params![kid, now],
            )
            .unwrap();
        assert!(write().is_err());
        store
            .conn
            .execute(
                "UPDATE credentials SET revoked_at=NULL WHERE cred_id=?1",
                [&kid],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE paired_machines SET unpaired_at=?2 WHERE host_id=?1",
                params![peer.host_id, now],
            )
            .unwrap();
        assert!(write().is_err());
    }

    #[test]
    fn invalid_es256_points_neither_queue_nor_enroll_from_vouch() {
        let dir = private_dir();
        let mut store = open(dir.path());
        let peer = Sender::new();
        let now = now_secs();
        let pairing = peer.pin(&mut store, now);
        let mut invalid = [0_u8; 65];
        invalid[0] = 4;
        let grants: Vec<Grant> = VOUCHED_CAPS
            .iter()
            .map(|cap| Grant::parse(cap.as_str()).unwrap())
            .collect();
        // A shape-only enrollment from an earlier host stays locally
        // stored, but cannot be propagated as a usable browser key.
        store
            .enroll(Kind::Owner, Alg::Es256, &invalid, "Invalid point", &grants)
            .unwrap();
        assert!(store.pending_vouches(&peer.host_id).unwrap().is_empty());
        let receiver = store.host_id().unwrap();
        let (payload, sig) = peer.sign(&statement(
            &peer,
            &receiver,
            VouchOp::Grant,
            &invalid,
            1,
            now,
        ));
        assert!(matches!(
            store.apply_vouch(&payload, &sig, &pairing, now).unwrap(),
            Err(Reject::InvalidKey)
        ));
    }

    #[test]
    fn migration_from_lineage_preserves_existing_pairings() {
        let dir = private_dir();
        let mut store = open(dir.path());
        let peer = Sender::new();
        let pairing = peer.pin(&mut store, 100);
        store
            .conn
            .execute_batch(
                "DROP TABLE vouch_rx_seq; DROP TABLE vouched_browser_keys;
             DROP TABLE vouch_tx_seq; DROP TABLE vouch_outbox;
             DROP TABLE vouch_reapproval;
             PRAGMA user_version=22;",
            )
            .unwrap();
        drop(store);

        let store = open(dir.path());
        assert_eq!(store.paired_machine(&peer.host_id).unwrap(), Some(pairing));
        assert!(store.all_pending_vouch_targets().unwrap().is_empty());
        assert!(store.vouched_browser_keys().unwrap().is_empty());
    }

    /// A sender's own view of the receiver: adds a browser key locally
    /// then uses the sender-side helpers to vouch for it to a paired
    /// peer, verifying both the queued state and the exact signed form.
    #[test]
    fn stage2_sender_builds_a_statement_a_receiver_accepts() {
        let dir = private_dir();
        let now = 1_700_000_000;
        let (key, cred_id) = fresh_browser_key();
        let mut sender_store = open(dir.path());
        // Pretend a paired peer whose host identity key we pin.
        let peer = Sender::new();
        let peer_pairing = peer.pin(&mut sender_store, now);
        // Locally approve the browser key on THIS (sender) host so it
        // is vouchable. `enroll_from_cli` triggers the sender-side
        // enqueue; we then read the queue and verify.
        drop(sender_store);
        enroll_from_cli(
            dir.path(),
            "owner",
            "es256",
            &STANDARD.encode(&key),
            "phone-chrome",
            &VOUCHED_CAPS
                .iter()
                .map(|c| c.as_str().to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let sender_store = open(dir.path());
        let queued = sender_store.pending_vouches(&peer_pairing.host_id).unwrap();
        assert_eq!(queued.len(), 1, "one grant per paired peer per key");
        assert_eq!(queued[0].cred_id, cred_id);
        assert_eq!(queued[0].op, VouchOp::Grant);
        assert_eq!(queued[0].seq, 1);
        // Now stand up a fresh receiver that pins the sender and tries
        // to apply the exact queued bytes.
        let receiver_dir = private_dir();
        let mut receiver_store = open(receiver_dir.path());
        let sender_host_public = {
            let mut s = open(dir.path());
            s.host_public_key().unwrap()
        };
        let sender_host_id = key_id(&sender_host_public);
        // The receiver needs the sender in `paired_machines` under the
        // sender's host key; a convenience dummy agent key is enough.
        let dummy_agent = [7u8; 32];
        receiver_store
            .pair_machine(&sender_host_public, &dummy_agent, "sender", now)
            .unwrap();
        let pairing = receiver_store
            .paired_machine(&sender_host_id)
            .unwrap()
            .unwrap();
        // The statement is addressed to `peer_pairing.host_id`, not to
        // this receiver. A properly firewalled receive-side rejects it
        // with WrongAudience before any effect.
        let outcome = receiver_store
            .apply_vouch(&queued[0].payload, &queued[0].signature, &pairing, now)
            .unwrap();
        assert!(
            matches!(outcome, Err(Reject::WrongAudience)),
            "cross-delivery must be rejected, got {outcome:?}"
        );
    }

    /// The round trip: sender's queued statement reaches the ACTUAL
    /// addressed receiver and is admitted as a grant with the lineage
    /// edge the receiver will cascade on unpair.
    ///
    /// `enroll_from_cli` reads the current wall clock when signing the
    /// vouch, so the receiver has to admit at a matching `now` for the
    /// signed expiry window to still be valid.
    #[test]
    fn stage2_sender_statement_is_accepted_by_the_addressed_receiver() {
        let now = super::super::store::now_secs();
        let (key, cred_id) = fresh_browser_key();
        // Receiver: a fresh host with its own identity.
        let receiver_dir = private_dir();
        let mut receiver_store = open(receiver_dir.path());
        let receiver_host_id = receiver_store.host_id().unwrap();
        // Sender: another fresh host; receiver pairs it in.
        let sender_dir = private_dir();
        let mut sender_store = open(sender_dir.path());
        let sender_host_public = sender_store.host_public_key().unwrap();
        let sender_host_id = key_id(&sender_host_public);
        let sender_agent = {
            let (_pkcs8, pub_bytes) = sender_store.agent_key().unwrap();
            pub_bytes
        };
        receiver_store
            .pair_machine(&sender_host_public, &sender_agent, "sender", now)
            .unwrap();
        let pairing_on_receiver = receiver_store
            .paired_machine(&sender_host_id)
            .unwrap()
            .unwrap();
        // The sender also records the receiver as a paired machine so
        // its enqueue path picks it up. The sender needs the
        // receiver's identity key and a receiver-side agent key — the
        // former is the receiver's host_id key, the latter does not
        // matter here.
        let receiver_host_public = {
            let mut s = open(receiver_dir.path());
            s.host_public_key().unwrap()
        };
        sender_store
            .pair_machine(&receiver_host_public, &[9u8; 32], "receiver", now)
            .unwrap();
        drop(sender_store);
        // Locally approve the browser key on the sender; this triggers
        // enqueue toward the receiver.
        enroll_from_cli(
            sender_dir.path(),
            "owner",
            "es256",
            &STANDARD.encode(&key),
            "phone-chrome",
            &VOUCHED_CAPS
                .iter()
                .map(|c| c.as_str().to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let sender_store = open(sender_dir.path());
        let pending = sender_store.pending_vouches(&receiver_host_id).unwrap();
        assert_eq!(pending.len(), 1);
        // The receiver admits the queued statement.
        let outcome = receiver_store
            .apply_vouch(
                &pending[0].payload,
                &pending[0].signature,
                &pairing_on_receiver,
                now,
            )
            .unwrap();
        assert!(
            matches!(outcome, Ok(Applied::Enrolled { .. })),
            "receiver should enrol, got {outcome:?}"
        );
        // The receiver now lists it as vouched.
        let listed = receiver_store.vouched_browser_keys().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].cred_id, cred_id);
        assert_eq!(listed[0].source_host_id, sender_host_id);
    }

    /// No onward vouching: a key already on this host only because
    /// another paired machine vouched for it (`approver LIKE
    /// 'pairing:*'`) is NOT re-vouched to a third machine.
    #[test]
    fn stage2_no_onward_vouching_of_pairing_approved_keys() {
        let now = 1_700_000_000;
        let (key, cred_id) = fresh_browser_key();
        let middle_dir = private_dir();
        let mut middle_store = open(middle_dir.path());
        // A -> middle: middle is paired to A (sender) AND to C (third
        // machine). A sends us a vouch for a key. We must NOT then
        // vouch it onward to C.
        let a = Sender::new();
        let pairing_a = a.pin(&mut middle_store, now);
        // Pair C into middle (receiver side of middle).
        let c_host = [5u8; 32];
        let c_agent = [6u8; 32];
        middle_store
            .pair_machine(&c_host, &c_agent, "C", now)
            .unwrap();
        let middle_host_id = middle_store.host_id().unwrap();
        // A vouches the key to middle.
        let (payload, sig) = a.sign(&statement(
            &a,
            &middle_host_id,
            VouchOp::Grant,
            &key,
            1,
            now,
        ));
        let outcome = middle_store
            .apply_vouch(&payload, &sig, &pairing_a, now)
            .unwrap();
        assert!(matches!(outcome, Ok(Applied::Enrolled { .. })));
        // Middle's sender-side set should NOT include this key: its
        // approver is `pairing:{a.host_id}`.
        let vouchable = middle_store.vouchable_browser_keys().unwrap();
        assert!(
            vouchable.iter().all(|k| k.cred_id != cred_id),
            "vouched key must not reappear in the sender-side vouchable set"
        );
        // The eligibility probe reports exactly that reason.
        middle_store.resync_vouch_grants(None, now).unwrap();
        assert!(middle_store.all_pending_vouch_targets().unwrap().is_empty());
    }

    /// `build_statement` refuses an uncleaned label so the sender
    /// cannot launder a label that would survive on the receiver.
    #[test]
    fn stage2_build_statement_refuses_uncleaned_label() {
        let now = 1_700_000_000;
        let dir = private_dir();
        let mut store = open(dir.path());
        let peer = Sender::new();
        let _pairing = peer.pin(&mut store, now);
        let (key, cred_id) = fresh_browser_key();
        let dirty = "  trailing-space ";
        let outcome = super::build_statement(
            &store.conn,
            &peer.host_id,
            VouchOp::Grant,
            &cred_id,
            &key,
            "es256",
            dirty,
            1,
            now,
        );
        assert!(outcome.is_err(), "uncleaned label must be refused");
    }
}
