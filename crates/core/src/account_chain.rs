//! Offline v1 account chain verification. No persistence or host admission.
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use serde::{de::DeserializeOwned, Serialize};
use serde_bytes::ByteBuf;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const GENESIS: &str = "conversations.chain.v1/genesis";
const ADD: &str = "conversations.chain.v1/add";
const REVOKE: &str = "conversations.chain.v1/revoke";
const POSSESSION: &str = "conversations.chain.v1/possession";

type Envelope = (ByteBuf, ByteBuf, ByteBuf);
type Body = (String, String, String, String, u32, String, String, String);

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Encoding,
    Context,
    Transition,
    Signature,
    Anchor,
    Rollback,
    Fork,
}

fn canonical<T: DeserializeOwned + Serialize>(wire: &[u8]) -> Result<T, Error> {
    let value: T = serde_cbor_2::from_slice(wire).map_err(|_| Error::Encoding)?;
    if serde_cbor_2::to_vec(&value).map_err(|_| Error::Encoding)? != wire {
        return Err(Error::Encoding);
    }
    Ok(value)
}

fn hex_bytes(value: &str, len: usize) -> Result<Vec<u8>, Error> {
    if value.len() != len * 2 || value.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(Error::Encoding);
    }
    hex::decode(value).map_err(|_| Error::Encoding)
}

fn public_key(value: &str) -> Result<VerifyingKey, Error> {
    let raw = hex_bytes(value, 65)?;
    if raw[0] != 4 {
        return Err(Error::Encoding);
    }
    VerifyingKey::from_sec1_bytes(&raw).map_err(|_| Error::Encoding)
}

fn check(key: &VerifyingKey, msg: &[u8], sig: &[u8]) -> Result<(), Error> {
    key.verify(
        msg,
        &Signature::from_slice(sig).map_err(|_| Error::Signature)?,
    )
    .map_err(|_| Error::Signature)
}

/// The caller independently authenticated the anchor key's endorsement of
/// this exact head, and retained its latest accepted (sequence, digest).
pub struct Pin<'a> {
    pub service: &'a str,
    pub account: &'a str,
    pub anchor_key: &'a str,
    pub anchor_head: &'a str,
    pub seen: Option<(u32, &'a str)>,
}

/// Verify a complete proposed history before returning membership at its tip.
/// The caller commits the returned digest only after successful verification.
pub fn membership(pin: &Pin<'_>, records: &[Vec<u8>], key: &str) -> Result<(String, bool), Error> {
    let mut active = HashSet::new();
    let mut parents = HashMap::<String, String>::new();
    let mut children = HashMap::<String, Vec<String>>::new();
    let mut head = String::new();
    let mut nonce = String::new();
    let mut anchored = false;
    let mut seen_matches = false;
    for (index, wire) in records.iter().enumerate() {
        if wire.len() > 8192 {
            return Err(Error::Encoding);
        }
        let (body, sig, proof): Envelope = canonical(wire)?;
        let (op, service, account, chain_nonce, seq, parent, signer, target): Body =
            canonical(&body)?;
        if service.is_empty()
            || account.is_empty()
            || service != pin.service
            || account != pin.account
        {
            return Err(Error::Context);
        }
        if seq as usize != index || parent != head {
            return Err(Error::Transition);
        }
        let author = public_key(&signer)?;
        let device = public_key(&target)?;
        check(&author, &body, &sig)?;
        if index == 0 {
            hex_bytes(&chain_nonce, 32)?;
            nonce.clone_from(&chain_nonce);
            if op != GENESIS || signer != target || !proof.is_empty() {
                return Err(Error::Transition);
            }
            active.insert(target.clone());
        } else {
            if nonce != chain_nonce || !active.contains(&signer) {
                return Err(Error::Transition);
            }
            match op.as_str() {
                ADD if !active.contains(&target) && !parents.contains_key(&target) => {
                    let msg =
                        serde_cbor_2::to_vec(&(POSSESSION, &body)).map_err(|_| Error::Encoding)?;
                    check(&device, &msg, &proof)?;
                    parents.insert(target.clone(), signer.clone());
                    children.entry(signer).or_default().push(target.clone());
                    active.insert(target);
                }
                REVOKE if proof.is_empty() && active.contains(&target) => {
                    let mut ancestor = &target;
                    while ancestor != &signer {
                        ancestor = parents.get(ancestor).ok_or(Error::Transition)?;
                    }
                    let mut pending = vec![target];
                    while let Some(key) = pending.pop() {
                        active.remove(&key);
                        pending.extend(children.remove(&key).unwrap_or_default());
                    }
                }
                _ => return Err(Error::Transition),
            }
        }
        head = hex::encode(Sha256::digest(&body));
        if head == pin.anchor_head {
            anchored = active.contains(pin.anchor_key);
        }
        if let Some((height, digest)) = pin.seen {
            if seq == height {
                seen_matches = head == digest;
            }
        }
    }
    if !anchored {
        return Err(Error::Anchor);
    }
    if let Some((height, _)) = pin.seen {
        if records.len() <= height as usize {
            return Err(Error::Rollback);
        }
        if !seen_matches {
            return Err(Error::Fork);
        }
    }
    Ok((head, active.contains(key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::HashMap;

    #[derive(Deserialize)]
    struct Fixtures {
        records: HashMap<String, String>,
        cases: Vec<Case>,
    }
    #[derive(Deserialize)]
    struct Case {
        name: String,
        history: Vec<String>,
        key: String,
        pin: FixturePin,
        error: Option<String>,
        head: Option<String>,
        member: Option<bool>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixturePin {
        service: String,
        account: String,
        anchor_key: String,
        anchor_head: String,
        seen: Option<(u32, String)>,
    }
    #[test]
    fn shared_vectors() {
        let f: Fixtures = serde_json::from_str(include_str!(
            "../../../frontend/src/lib/fixtures/account-chain-v1.json"
        ))
        .unwrap();
        for case in f.cases {
            let p = case.pin;
            let history = case
                .history
                .iter()
                .map(|id| hex::decode(&f.records[id]).unwrap())
                .collect::<Vec<_>>();
            let pin = Pin {
                service: &p.service,
                account: &p.account,
                anchor_key: &p.anchor_key,
                anchor_head: &p.anchor_head,
                seen: p.seen.as_ref().map(|(s, d)| (*s, d.as_str())),
            };
            let got = membership(&pin, &history, &case.key).map_err(|e| format!("{e:?}"));
            let want = match case.error {
                Some(error) => Err(error),
                None => Ok((case.head.unwrap(), case.member.unwrap())),
            };
            assert_eq!(got, want, "{}", case.name);
        }
    }
}
