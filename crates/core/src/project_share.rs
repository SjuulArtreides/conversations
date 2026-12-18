//! Host-signed claim that lets a private project keep its id when it becomes a
//! shared (server) project.
//!
//! The host signs a short-lived statement "this account may create the shared
//! project with this id, and this is the machine that holds it". The server
//! verifies the exact bytes against the presented Ed25519 key, derives the host
//! id from the key, and requires the signed `owner` to be the authenticated
//! account. A claim does not authorize anything beyond creating that one
//! project and linking that one host.

use serde::{Deserialize, Serialize};

/// Domain separation for share-claim signatures (distinct from publication,
/// operation and host-statement signatures).
pub const PROJECT_CLAIM_DOMAIN: &[u8] = b"conversations-project-claim/v1\n";
/// Protocol version carried in every claim.
pub const PROJECT_CLAIM_VERSION: u8 = 1;
/// Lifetime of a freshly signed claim, in seconds.
pub const PROJECT_CLAIM_TTL_SECS: u64 = 300;
/// Longest lifetime (`exp - iat`) the server accepts, in seconds.
pub const PROJECT_CLAIM_MAX_TTL_SECS: u64 = 600;
/// How far in the future `iat` may be, in seconds (clock skew allowance).
pub const PROJECT_CLAIM_MAX_SKEW_SECS: u64 = 60;
/// Largest signed claim payload.
pub const PROJECT_CLAIM_MAX_OP_BYTES: usize = 2 * 1024;

/// A claim as carried in `POST /api/projects`. All fields are base64url without
/// padding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectClaim {
    /// The host's Ed25519 public key (32 bytes).
    pub host_key: String,
    /// The exact signed payload bytes: a JSON [`ProjectClaimOp`].
    pub op: String,
    /// Signature over `PROJECT_CLAIM_DOMAIN || op bytes`.
    pub sig: String,
}

/// The signed payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectClaimOp {
    pub v: u8,
    /// `base64url(SHA-256(host public key))`.
    pub host: String,
    /// The central account that may use this claim.
    pub owner: String,
    /// The project id, a lowercase hyphenated UUID.
    pub project: String,
    /// Issued-at and expiry, Unix seconds.
    pub iat: u64,
    pub exp: u64,
}

/// The exact bytes a host signs for `op_bytes`.
pub fn claim_signed_message(op_bytes: &[u8]) -> Vec<u8> {
    let mut message = PROJECT_CLAIM_DOMAIN.to_vec();
    message.extend_from_slice(op_bytes);
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publication::signed_message;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};

    fn keypair() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    fn op_bytes() -> Vec<u8> {
        serde_json::to_vec(&ProjectClaimOp {
            v: PROJECT_CLAIM_VERSION,
            host: "h".into(),
            owner: "a@x.com".into(),
            project: "00000000-0000-4000-8000-000000000000".into(),
            iat: 10,
            exp: 310,
        })
        .unwrap()
    }

    #[test]
    fn claim_round_trips_and_verifies_under_its_own_domain() {
        let pair = keypair();
        let bytes = op_bytes();
        let sig = pair.sign(&claim_signed_message(&bytes));
        let key = UnparsedPublicKey::new(&ED25519, pair.public_key().as_ref());
        key.verify(&claim_signed_message(&bytes), sig.as_ref())
            .unwrap();
        let op: ProjectClaimOp = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(op.exp - op.iat, PROJECT_CLAIM_TTL_SECS);
        assert_eq!(serde_json::to_vec(&op).unwrap(), bytes);
    }

    #[test]
    fn a_publication_signature_is_not_a_claim() {
        let pair = keypair();
        let bytes = op_bytes();
        let sig = pair.sign(&signed_message(&bytes));
        let key = UnparsedPublicKey::new(&ED25519, pair.public_key().as_ref());
        assert!(key
            .verify(&claim_signed_message(&bytes), sig.as_ref())
            .is_err());
    }

    #[test]
    fn claims_reject_unknown_fields() {
        let bad = r#"{"v":1,"host":"h","owner":"a","project":"p","iat":1,"exp":2,"x":1}"#;
        assert!(serde_json::from_str::<ProjectClaimOp>(bad).is_err());
    }
}
