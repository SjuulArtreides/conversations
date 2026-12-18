//! Verification of a host-signed project claim carried by `POST /api/projects`.
//!
//! The account session only identifies the caller. The claim is signed by the
//! host's Ed25519 key over the exact payload bytes; the server derives the host
//! id from the presented key and requires the signed `owner` to be the signed-in
//! account, so a claim cannot be used by another account. A claim is only an
//! offer to create one project id and link one host, valid for a few minutes.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use conversations_core::project_share::{
    claim_signed_message, ProjectClaim, ProjectClaimOp, PROJECT_CLAIM_MAX_OP_BYTES,
    PROJECT_CLAIM_MAX_SKEW_SECS, PROJECT_CLAIM_MAX_TTL_SECS, PROJECT_CLAIM_VERSION,
};

use crate::error::{AppError, Result};
use crate::store::ClaimedHost;

/// A verified claim: the project id to create and the host to link.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedClaim {
    pub project_id: String,
    pub host_id: String,
    pub host_descriptor: String,
}

fn bad(message: &str) -> AppError {
    AppError::BadRequest(message.into())
}

fn decode(value: &str, what: &str, max: usize) -> Result<Vec<u8>> {
    if value.len() > max / 3 * 4 + 4 {
        return Err(AppError::PayloadTooLarge(format!("{what} is too large")));
    }
    B64.decode(value)
        .map_err(|_| AppError::BadRequest(format!("{what} is not base64url")))
}

fn sha256_b64(bytes: &[u8]) -> String {
    B64.encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// Check `claim` for `viewer` at `now` (Unix seconds).
pub fn verify(claim: &ProjectClaim, viewer: Option<&str>, now: i64) -> Result<VerifiedClaim> {
    let Some(viewer) = viewer else {
        return Err(AppError::Forbidden(
            "sign in to make a project shared".into(),
        ));
    };
    let key = decode(&claim.host_key, "host_key", 32)?;
    let op_bytes = decode(&claim.op, "op", PROJECT_CLAIM_MAX_OP_BYTES)?;
    let sig = decode(&claim.sig, "sig", 64)?;
    if key.len() != 32 || op_bytes.len() > PROJECT_CLAIM_MAX_OP_BYTES {
        return Err(bad("invalid host key or claim"));
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
        .verify(&claim_signed_message(&op_bytes), &sig)
        .map_err(|_| AppError::Forbidden("project claim signature is invalid".into()))?;
    let op: ProjectClaimOp =
        serde_json::from_slice(&op_bytes).map_err(|_| bad("malformed project claim"))?;
    if op.v != PROJECT_CLAIM_VERSION {
        return Err(bad("unsupported project claim version"));
    }
    let host_id = sha256_b64(&key);
    if op.host != host_id {
        return Err(AppError::Forbidden(
            "the claim names a different host than its key".into(),
        ));
    }
    if op.owner.trim().to_lowercase() != viewer.trim().to_lowercase() {
        return Err(AppError::Forbidden(
            "the claim belongs to a different account".into(),
        ));
    }
    let canonical = uuid::Uuid::parse_str(&op.project)
        .map(|u| u.hyphenated().to_string() == op.project)
        .unwrap_or(false);
    if !canonical {
        return Err(bad("project must be a lowercase hyphenated UUID"));
    }
    let now = u64::try_from(now).unwrap_or(0);
    if op.exp < op.iat
        || op.exp - op.iat > PROJECT_CLAIM_MAX_TTL_SECS
        || op.iat > now.saturating_add(PROJECT_CLAIM_MAX_SKEW_SECS)
    {
        return Err(bad("invalid project claim lifetime"));
    }
    if now > op.exp {
        return Err(bad("the project claim has expired; try again"));
    }
    Ok(VerifiedClaim {
        project_id: op.project,
        host_id,
        host_descriptor: format!("chd1.{}", B64.encode(&key)),
    })
}

impl VerifiedClaim {
    pub fn into_host(self, owner_email: &str, label: String) -> ClaimedHost {
        ClaimedHost {
            project_id: self.project_id,
            owner_email: owner_email.to_string(),
            host_id: self.host_id,
            host_descriptor: self.host_descriptor,
            label,
        }
    }
}
