//! Sender side of signed agent messaging, and the local helpers the MCP tools
//! use for the inbox and same-machine handoff.
//!
//! Identity: this host owns one Ed25519 AGENT key (separate from the host
//! identity key, kept in `authz.db`). The receiving host's owner approves its
//! public key for explicit session grants or enrolls it at machine pairing.
//! Private machine routes come from signed peer directories. Explicit session
//! routes use descriptors pinned by the local owner.

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64},
    Engine,
};
use ring::{digest, signature};

use super::authz::{
    self,
    envelope::{
        agent_message_id, key_id, valid_session_id, DOMAIN_OP, MAX_PAIRED_BRIEF_BYTES,
        MAX_PAIRED_CWD_BYTES, MAX_PAIRED_IDEM_BYTES, MAX_REPLY_TEXT_BYTES,
    },
    store::{PairedMachine, PairedStartSendRow, SendRow, Store},
};

pub const HOST_DESCRIPTOR_PREFIX: &str = authz::attest::DESCRIPTOR_PREFIX;

/// The runtime directory this process talks to: the wrapper-provided one, else
/// the default.
pub fn local_dir() -> PathBuf {
    std::env::var_os("CONVERSATIONS_HOST_DIR")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".conversations-host-local")
        })
}

/// Resolve the existing host for this server before choosing the local default.
pub fn runtime_for(server: &str) -> PathBuf {
    crate::commands::host_owner::HostOwner::running_runtime(server).unwrap_or_else(local_dir)
}

fn open(dir: &Path) -> Result<Store> {
    authz::ensure_dir(dir)?;
    Store::open(dir)
}

/// `(standard-base64 public key, key id)` of this host's agent key, to approve on
/// the recipient with `credential add --kind agent --public-key …`.
pub fn agent_public(dir: &Path) -> Result<(String, String)> {
    let (_, public) = open(dir)?.agent_key()?;
    Ok((STANDARD.encode(&public), key_id(&public)))
}

/// Sign a `/api/user-keys` publication statement with this host's Ed25519 agent
/// key so teammates can discover and approve this machine's read-only agent key
/// in the web Share dialog (publication never grants authority by itself).
pub fn sign_user_key_publication(dir: &Path, payload: &str) -> Result<String> {
    const USER_KEY_DOMAIN: &str = "conversations-browser-key/v1\n";
    let (pkcs8, _) = open(dir)?.agent_key()?;
    let pair = signature::Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| anyhow::anyhow!("corrupted agent key"))?;
    let mut message = USER_KEY_DOMAIN.as_bytes().to_vec();
    message.extend_from_slice(payload.as_bytes());
    Ok(B64.encode(pair.sign(&message).as_ref()))
}

/// Pin a recipient: its host descriptor (`chd1.…`) and one of its sessions.
pub fn pair_peer(dir: &Path, descriptor: &str, session: &str, label: &str) -> Result<String> {
    ensure!(
        !label.is_empty() && label.len() <= 64 && !label.chars().any(char::is_control),
        "label must be 1-64 printable characters"
    );
    let key = descriptor
        .strip_prefix(HOST_DESCRIPTOR_PREFIX)
        .context("not a host descriptor (expected `chd1.…` from `credential descriptor`)")?;
    let key = B64.decode(key).context("descriptor is not base64url")?;
    ensure!(key.len() == 32, "descriptor key must be 32 bytes");
    let host_id = key_id(&key);
    let url;
    let session = if valid_session_id(session) {
        session
    } else {
        url = reqwest::Url::parse(session)
            .context("expected a lowercase session UUID or private session link")?;
        ensure!(
            matches!(url.scheme(), "http" | "https") && url.has_host(),
            "expected a private session link"
        );
        let id = url
            .path()
            .strip_prefix("/private/")
            .filter(|id| valid_session_id(id))
            .context("expected /private/<session UUID>")?;
        let mut hosts = url.query_pairs().filter(|(k, _)| k == "host");
        ensure!(
            hosts.next().is_some_and(|(_, value)| value == host_id) && hosts.next().is_none(),
            "private link must name exactly one host matching the verified descriptor"
        );
        id
    };
    open(dir)?.target_add(session, &host_id, &key, label)?;
    Ok(host_id)
}

pub struct Prepared {
    pub message_id: String,
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub kid: String,
    pub payload: Vec<u8>,
    pub sig: Vec<u8>,
}

impl Prepared {
    pub async fn exchange_local(&self, dir: &Path) -> Result<(String, Option<String>)> {
        use super::protocol::{ClientMessage, ServerMessage};
        match super::request(
            dir,
            ClientMessage::LocalAgentOperation {
                p: B64.encode(&self.payload),
                s: B64.encode(&self.sig),
                k: self.kid.clone(),
            },
        )
        .await?
        {
            ServerMessage::LocalAgentResult { status, detail } => {
                Ok((status.as_str().into(), detail))
            }
            ServerMessage::Error { message } => bail!("{message}"),
            _ => bail!("this host does not support local agent messaging; update the host"),
        }
    }

    pub fn is_paired_message(&self) -> bool {
        matches!(
            authz::envelope::claimed_operation(&self.payload).as_deref(),
            Some("agent.paired.message" | "agent.paired.status")
        )
    }
}

/// Deterministic operation id (`jti`) for one attempt of a logical send. The
/// message id is [`agent_message_id`] of this and the signing key.
fn operation_id(source: &str, target: &str, idem: &str, attempt: i64) -> String {
    let mut input = b"conversations-agent-message/v2\n".to_vec();
    for part in [source, target, idem, &attempt.to_string()] {
        input.extend_from_slice(&(part.len() as u32).to_be_bytes());
        input.extend_from_slice(part.as_bytes());
    }
    digest::digest(&digest::SHA256, &input)
        .as_ref()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Digest of what the caller asked for, independent of any signing time.
fn request_digest(source: &str, target: &str, text: &str, reply_to: Option<&str>) -> Vec<u8> {
    let mut input = b"conversations-agent-request/v1\n".to_vec();
    for part in [source, target, text, reply_to.unwrap_or("\u{0}none")] {
        input.extend_from_slice(&(part.len() as u32).to_be_bytes());
        input.extend_from_slice(part.as_bytes());
    }
    digest::digest(&digest::SHA256, &input).as_ref().to_vec()
}

fn sign_op(
    store: &mut Store,
    host_id: &str,
    target: &str,
    op: &str,
    args: serde_json::Value,
    jti: &str,
    now: i64,
) -> Result<(String, Vec<u8>, Vec<u8>)> {
    sign_op_for(store, host_id, target, op, args, jti, now, 60)
}

#[allow(clippy::too_many_arguments)]
fn sign_op_for(
    store: &mut Store,
    host_id: &str,
    target: &str,
    op: &str,
    args: serde_json::Value,
    jti: &str,
    now: i64,
    lifetime: i64,
) -> Result<(String, Vec<u8>, Vec<u8>)> {
    let (pkcs8, public) = store.agent_key()?;
    let kid = key_id(&public);
    let payload = serde_json::to_vec(&serde_json::json!({
        "v": 1, "typ": "op", "aud": host_id, "kid": kid, "dlg": null,
        "op": op, "sess": target, "jti": jti,
        "iat": now, "exp": now + lifetime, "args": args,
    }))?;
    if op == "agent.paired.start" {
        ensure!(
            payload.len() <= authz::envelope::MAX_PAYLOAD_BYTES,
            "paired start request is too large after JSON encoding; shorten the brief or working directory"
        );
    }
    let pair = signature::Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| anyhow::anyhow!("agent key is unreadable"))?;
    let mut signed = DOMAIN_OP.to_vec();
    signed.extend_from_slice(&payload);
    let sig = pair.sign(&signed).as_ref().to_vec();
    Ok((kid, payload, sig))
}

/// A `peer.offer` for a private channel to `host_id`, signed with this host's
/// agent key: the same envelope and domain as every agent operation.
pub(super) fn sign_peer_offer(
    dir: &Path,
    host_id: &str,
    args: serde_json::Value,
) -> Result<(String, Vec<u8>, Vec<u8>)> {
    sign_op(
        &mut open(dir)?,
        host_id,
        authz::envelope::HOST_SCOPE,
        "peer.offer",
        args,
        &uuid::Uuid::new_v4().simple().to_string(),
        authz::store::now_secs(),
    )
}

/// Any operation for the host `host_key` (pinned by the caller), signed with
/// this machine's agent key and ready for `private_peer::exchange`. What it may
/// do there is decided by that host: for a paired machine, everything its owner
/// can. Stream frames (`session.input`) need a `lifetime` of at most 30 s.
pub fn prepare_op(
    dir: &Path,
    host_key: &[u8],
    sess: &str,
    op: &str,
    args: serde_json::Value,
    lifetime: i64,
) -> Result<Prepared> {
    let host_id = key_id(host_key);
    let jti = uuid::Uuid::new_v4().simple().to_string();
    let (kid, payload, sig) = sign_op_for(
        &mut open(dir)?,
        &host_id,
        sess,
        op,
        args,
        &jti,
        authz::store::now_secs(),
        lifetime,
    )?;
    Ok(Prepared {
        message_id: jti,
        host_id,
        host_key: host_key.to_vec(),
        kid,
        payload,
        sig,
    })
}

/// States the recipient host vouches for once it has admitted a message.
const ADMITTED: [&str; 3] = ["queued", "received", "acknowledged"];

fn payload_field(payload: &[u8], pointer: &str) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(payload)
        .ok()?
        .pointer(pointer)?
        .as_str()
        .map(str::to_owned)
}

/// Whether `reply` is a message `source` received from `target`, sent by the
/// host this machine pins for `target`. Only such a reply may acknowledge it.
fn answers(store: &Store, source: &str, target: &str, host_id: &str, reply: &str) -> Result<bool> {
    Ok(matches!(
        store.inbox_origin(source, reply)?,
        Some((from, Some(from_host))) if from == target && from_host == host_id
    ))
}

/// Record a state the recipient host vouched for in a signed answer and return
/// the send as stored. A reply whose admission is confirmed acknowledges, in the
/// same transaction, the message it answers in this host's own inbox: only
/// then, and only for the message's real sender.
fn record(store: &mut Store, row: &SendRow, state: &str, now: i64) -> Result<SendRow> {
    let reply = match payload_field(&row.payload, "/args/reply_to") {
        Some(reply) if answers(store, &row.source, &row.target, &row.host_id, &reply)? => {
            Some(reply)
        }
        _ => None,
    };
    store
        .send_settle(row, state, now, reply.as_deref())?
        .context("the send is no longer recorded")
}

/// How a stored send state reads to its sender.
fn shown(state: String) -> String {
    if state == "prepared" {
        "unconfirmed".into()
    } else {
        state
    }
}

/// A FRESH signed status request for the message `row` carries.
fn status_query(store: &mut Store, row: &SendRow, host_key: Vec<u8>, now: i64) -> Result<Prepared> {
    let jti = payload_field(&row.payload, "/jti").context("stored envelope has no operation id")?;
    let paired = payload_field(&row.payload, "/op").as_deref() == Some("agent.paired.message");
    let mut args = serde_json::json!({"session": row.target, "message": jti});
    if paired {
        args["source"] = serde_json::json!(row.source);
    }
    let (kid, payload, sig) = sign_op(
        store,
        &row.host_id,
        &row.target,
        if paired {
            "agent.paired.status"
        } else {
            "agent.status"
        },
        args,
        &uuid::Uuid::new_v4().simple().to_string(),
        now,
    )?;
    Ok(Prepared {
        message_id: row.message_id.clone(),
        host_id: row.host_id.clone(),
        host_key,
        kid,
        payload,
        sig,
    })
}

fn prepared_from(row: &SendRow, host_key: Vec<u8>) -> Prepared {
    Prepared {
        message_id: row.message_id.clone(),
        host_id: row.host_id.clone(),
        host_key,
        kid: row.kid.clone(),
        payload: row.payload.clone(),
        sig: row.sig.clone(),
    }
}

/// What a send should do next.
pub enum Begin {
    /// The recipient host already holds it: its signed state.
    Done(SendRow),
    /// Post exactly these stored bytes.
    Post(Prepared),
}

fn sign_attempt(
    store: &mut Store,
    row: &mut SendRow,
    host_key: &[u8],
    text: &str,
    reply_to: Option<&str>,
    now: i64,
    paired: bool,
) -> Result<Prepared> {
    let jti = operation_id(&row.source, &row.target, &row.idem, row.attempt);
    let source_host = store.host_id()?;
    let (kid, payload, sig) = sign_op(
        store,
        &row.host_id,
        &row.target,
        if paired {
            "agent.paired.message"
        } else {
            "agent.message"
        },
        serde_json::json!({
            "session": row.target, "source": row.source, "source_host": source_host,
            "text": text, "reply_to": reply_to,
        }),
        &jti,
        now,
    )?;
    row.message_id = agent_message_id(&kid, &jti);
    (
        row.kid,
        row.payload,
        row.sig,
        row.exp,
        row.state,
        row.detail,
    ) = (kid, payload, sig, now + 60, "prepared".into(), None);
    store.send_put(row)?;
    Ok(prepared_from(row, host_key.to_vec()))
}

/// Decide what a send does. The FIRST signed envelope is persisted BEFORE any
/// network use, so a retry (later, after a restart, after a lost answer) reuses
/// the same bytes; a different body, reply, source or target under the same
/// idempotency key is refused.
#[allow(clippy::too_many_arguments)]
pub fn begin_send(
    dir: &Path,
    source: &str,
    target: &str,
    text: &str,
    reply_to: Option<&str>,
    idem: &str,
    now: i64,
    machine: Option<&PairedMachine>,
    local: bool,
) -> Result<Begin> {
    ensure!(valid_session_id(source), "invalid source session");
    ensure!(valid_session_id(target), "invalid recipient session");
    ensure!(
        (1..=128).contains(&idem.len()),
        "idempotency_key must be 1-128 bytes"
    );
    ensure!(
        !text.trim().is_empty() && text.len() <= MAX_REPLY_TEXT_BYTES && !text.contains('\0'),
        "message text must be 1-{MAX_REPLY_TEXT_BYTES} bytes"
    );
    let mut store = open(dir)?;
    if local {
        store.link_local_recipient(source, target)?;
    }
    let (host_id, host_key, _) = if let Some(machine) = machine {
        ensure!(
            store.paired_machine(&machine.host_id)?.as_ref() == Some(machine),
            "machine pairing changed during discovery"
        );
        (
            machine.host_id.clone(),
            machine.host_key.clone(),
            machine.label.clone(),
        )
    } else {
        store.target(target)?.with_context(|| {
            format!(
                "recipient {target} is not paired on this machine. Pair it with \
             `credential pair-peer --host <descriptor> --session {target} --label <name>`; \
             discovery results are not trusted to choose a destination"
            )
        })?
    };
    ensure!(
        !local || host_id == store.host_id()?,
        "local recipient conflicts with a pinned host"
    );
    let digest = request_digest(source, target, text, reply_to);
    if let Some(row) = store.send_get(source, target, idem)? {
        ensure!(
            row.request_sha256 == digest,
            "idempotency key already used for a different message"
        );
        ensure!(
            row.host_id == host_id && (payload_field(&row.payload, "/op").as_deref() == Some("agent.paired.message")) == machine.is_some(),
            "the recipient pairing changed since this message was prepared; use a new idempotency key"
        );
        return Ok(match row.state.as_str() {
            "prepared" if store.local_agent_key_id()?.as_deref() != Some(row.kid.as_str()) => {
                bail!(PREVIOUS_AGENT_KEY)
            }
            "prepared" if now <= row.exp => Begin::Post(prepared_from(&row, host_key)),
            "prepared" => bail!(
                "delivery unknown for message {}; the signed request expired. Use messages_status with this message_id before deciding whether to send a new message",
                row.message_id
            ),
            _ => Begin::Done(row),
        });
    }
    if let Some(reply) = reply_to {
        ensure!(
            answers(&store, source, target, &host_id, reply)?,
            "reply_to must be a message this session received from {target}, sent by the host paired for it"
        );
    }
    let mut row = SendRow {
        source: source.into(),
        target: target.into(),
        idem: idem.into(),
        request_sha256: digest,
        attempt: 1,
        message_id: String::new(),
        payload: Vec::new(),
        sig: Vec::new(),
        kid: String::new(),
        host_id,
        exp: 0,
        state: "prepared".into(),
        detail: None,
        checked_at: None,
    };
    let prepared = sign_attempt(
        &mut store,
        &mut row,
        &host_key,
        text,
        reply_to,
        now,
        machine.is_some(),
    )?;
    Ok(Begin::Post(prepared))
}

/// Record that the recipient host admitted attempt `message_id` (its signed
/// answer) and return the send's state as now stored.
pub fn mark_queued(
    dir: &Path,
    source: &str,
    target: &str,
    idem: &str,
    message_id: &str,
    now: i64,
) -> Result<String> {
    let mut store = open(dir)?;
    let mut row = store
        .send_get(source, target, idem)?
        .context("the send is no longer recorded")?;
    row.message_id = message_id.to_owned();
    Ok(shown(record(&mut store, &row, "queued", now)?.state))
}

/// What a request for a paired-machine session start should do next.
pub enum BeginPairedStart {
    /// The target host already vouched for this request; the recorded outcome
    /// is reported without a new network attempt.
    Done {
        child: String,
        host_id: String,
        label: String,
        state: String,
    },
    /// Post exactly these stored bytes to the target.
    Post {
        prepared: Prepared,
        lookup: bool,
        child: String,
        label: String,
    },
}

/// Bind a semantic paired-start request to its signed envelope. Any mismatch
/// in brief, cwd, agent or (target) child UUID under the same source session
/// and idempotency key is refused rather than signed again.
#[allow(clippy::too_many_arguments)]
fn paired_start_digest(
    source: &str,
    host_id: &str,
    child: &str,
    agent: &str,
    cwd: Option<&str>,
    brief: &str,
    launcher: Option<&str>,
    model: Option<&str>,
) -> Vec<u8> {
    let mut input = b"conversations-paired-start/v1\n".to_vec();
    for part in [
        source,
        host_id,
        child,
        agent,
        cwd.unwrap_or(""),
        brief,
        launcher.unwrap_or(""),
        model.unwrap_or(""),
    ] {
        input.extend_from_slice(&(part.len() as u32).to_be_bytes());
        input.extend_from_slice(part.as_bytes());
    }
    digest::digest(&digest::SHA256, &input).as_ref().to_vec()
}

/// Sign a fresh paired-start envelope and store it before the first exchange.
#[allow(clippy::too_many_arguments)]
fn sign_paired_start(
    store: &mut Store,
    machine: &PairedMachine,
    source: &str,
    child: &str,
    agent: &str,
    cwd: Option<&str>,
    brief: &str,
    launcher: Option<&str>,
    idem: &str,
    model_json: Option<&serde_json::Value>,
    now: i64,
    lifetime: i64,
) -> Result<Prepared> {
    let mut args = serde_json::json!({
        "session": child,
        "source": source,
        "source_host": store.host_id()?,
        "agent": agent,
        "brief": brief,
        "idem": idem,
    });
    if let Some(cwd) = cwd {
        args["cwd"] = serde_json::Value::String(cwd.into());
    }
    if let Some(launcher) = launcher {
        args["launcher"] = serde_json::Value::String(launcher.into());
    }
    if let Some(model) = model_json {
        args["model"] = model.clone();
    }
    let jti = uuid::Uuid::new_v4().simple().to_string();
    let (kid, payload, sig) = sign_op_for(
        store,
        &machine.host_id,
        child,
        "agent.paired.start",
        args,
        &jti,
        now,
        lifetime,
    )?;
    Ok(Prepared {
        message_id: child.to_owned(),
        host_id: machine.host_id.clone(),
        host_key: machine.host_key.clone(),
        kid,
        payload,
        sig,
    })
}

/// Decide what a paired-machine session start does. Like [`begin_send`], the
/// FIRST signed envelope is persisted BEFORE any network use. A retry (later,
/// after a restart, after a lost answer) reuses the same bytes; a different
/// brief, agent, directory, launcher, model or target under the same source
/// session and idempotency key is refused rather than signed again.
#[allow(clippy::too_many_arguments)]
pub fn begin_paired_start(
    dir: &Path,
    source: &str,
    machine: &PairedMachine,
    agent: &str,
    cwd: Option<&str>,
    brief: &str,
    launcher: Option<&str>,
    idem: &str,
    model: Option<&serde_json::Value>,
    now: i64,
) -> Result<BeginPairedStart> {
    ensure!(valid_session_id(source), "invalid source session");
    ensure!(
        (1..=MAX_PAIRED_IDEM_BYTES).contains(&idem.len()),
        "idempotency_key must be 1-{MAX_PAIRED_IDEM_BYTES} bytes"
    );
    ensure!(
        !brief.trim().is_empty() && brief.len() <= MAX_PAIRED_BRIEF_BYTES && !brief.contains('\0'),
        "brief must be 1-{MAX_PAIRED_BRIEF_BYTES} bytes"
    );
    if let Some(cwd) = cwd {
        ensure!(
            !cwd.is_empty()
                && cwd.len() <= MAX_PAIRED_CWD_BYTES
                && !cwd.contains('\0')
                && !cwd.chars().any(char::is_control),
            "cwd must be 1-{MAX_PAIRED_CWD_BYTES} bytes, no NUL or control characters, or omitted to use the target's default"
        );
    }
    let model_str = model
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| model.map(ToString::to_string));
    let mut store = open(dir)?;
    ensure!(
        store.paired_machine(&machine.host_id)?.as_ref() == Some(machine),
        "machine pairing changed since discovery"
    );
    if let Some(row) = store.paired_start_send_get(source, idem)? {
        return use_paired_start_send(
            &mut store,
            row,
            machine,
            agent,
            cwd,
            brief,
            launcher,
            model_str.as_deref(),
            now,
        );
    }

    let child = uuid::Uuid::new_v4().hyphenated().to_string();
    let lifetime = if cfg!(debug_assertions)
        && std::env::var_os("CONVERSATIONS_TEST_SHORT_PAIRED_START")
            .is_some_and(|marker| std::path::Path::new(&marker).exists())
    {
        6
    } else {
        120
    };
    let prepared = sign_paired_start(
        &mut store, machine, source, &child, agent, cwd, brief, launcher, idem, model, now,
        lifetime,
    )?;
    let digest = paired_start_digest(
        source,
        &machine.host_id,
        &child,
        agent,
        cwd,
        brief,
        launcher,
        model_str.as_deref(),
    );
    let row = PairedStartSendRow {
        source_session: source.to_owned(),
        host_id: machine.host_id.clone(),
        idem: idem.to_owned(),
        request_sha256: digest,
        child: child.clone(),
        payload: prepared.payload.clone(),
        sig: prepared.sig.clone(),
        kid: prepared.kid.clone(),
        exp: now + lifetime,
        state: "prepared".into(),
        detail: None,
    };
    if !store.paired_start_send_put(&row)? {
        let winner = store
            .paired_start_send_get(source, idem)?
            .context("paired start reservation disappeared")?;
        return use_paired_start_send(
            &mut store,
            winner,
            machine,
            agent,
            cwd,
            brief,
            launcher,
            model_str.as_deref(),
            now,
        );
    }
    Ok(BeginPairedStart::Post {
        prepared,
        lookup: false,
        child,
        label: machine.label.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
fn use_paired_start_send(
    store: &mut Store,
    row: PairedStartSendRow,
    machine: &PairedMachine,
    agent: &str,
    cwd: Option<&str>,
    brief: &str,
    launcher: Option<&str>,
    model: Option<&str>,
    now: i64,
) -> Result<BeginPairedStart> {
    // The source binds one (source_session, idempotency_key) to one target
    // and one child. Using the same key against a different paired target
    // is refused rather than signed into a second start.
    ensure!(
        row.host_id == machine.host_id,
        "idempotency key already used for a paired start on another machine"
    );
    let digest = paired_start_digest(
        &row.source_session,
        &machine.host_id,
        &row.child,
        agent,
        cwd,
        brief,
        launcher,
        model,
    );
    ensure!(
        row.request_sha256 == digest,
        "idempotency key already used for a different paired-machine start"
    );
    Ok(match row.state.as_str() {
        "prepared" if now <= row.exp => BeginPairedStart::Post {
            prepared: Prepared {
                message_id: row.child.clone(),
                host_id: row.host_id.clone(),
                host_key: machine.host_key.clone(),
                kid: row.kid.clone(),
                payload: row.payload.clone(),
                sig: row.sig.clone(),
            },
            lookup: false,
            child: row.child.clone(),
            label: machine.label.clone(),
        },
        "prepared" | "uncertain" => {
            let args = serde_json::json!({
                "session": row.child,
                "source": row.source_session,
                "source_host": store.host_id()?,
                "idem": row.idem,
                "start_sha256": B64.encode(digest::digest(&digest::SHA256, &row.payload)),
            });
            let (kid, payload, sig) = sign_op(
                store,
                &row.host_id,
                &row.child,
                "agent.paired.start.outcome",
                args,
                &uuid::Uuid::new_v4().simple().to_string(),
                now,
            )?;
            BeginPairedStart::Post {
                prepared: Prepared {
                    message_id: row.child.clone(),
                    host_id: row.host_id,
                    host_key: machine.host_key.clone(),
                    kid,
                    payload,
                    sig,
                },
                lookup: true,
                child: row.child,
                label: machine.label.clone(),
            }
        }
        state => BeginPairedStart::Done {
            child: row.child.clone(),
            host_id: row.host_id.clone(),
            label: machine.label.clone(),
            state: state.to_owned(),
        },
    })
}

/// Record that the target host admitted this paired-start (or that it replayed
/// an earlier one), and return the state as now stored.
pub fn mark_paired_started(
    dir: &Path,
    source: &str,
    idem: &str,
    state: &str,
    detail: Option<&str>,
) -> Result<()> {
    open(dir)?.paired_start_send_settle(source, idem, state, detail)
}

/// Resolve the paired send row for a child UUID, used by `sessions_end` to
/// route the end request to the machine the start went to.
pub fn paired_start_by_child(dir: &Path, child: &str) -> Result<Option<PairedStartSendRow>> {
    open(dir)?.paired_start_send_by_child(child)
}

/// A FRESH signed `agent.paired.end` for a child this source previously
/// started on `machine`. The envelope travels on the private channel; the
/// target's `authority_denial` re-checks the pairing, the recorded start and
/// the guest-typing rule.
pub fn prepare_paired_end(
    dir: &Path,
    machine: &PairedMachine,
    source: &str,
    child: &str,
    now: i64,
) -> Result<Prepared> {
    let mut store = open(dir)?;
    ensure!(
        store.paired_machine(&machine.host_id)?.as_ref() == Some(machine),
        "machine pairing changed since discovery"
    );
    let args = serde_json::json!({
        "session": child,
        "source": source,
        "source_host": store.host_id()?,
    });
    let jti = uuid::Uuid::new_v4().simple().to_string();
    let (kid, payload, sig) = sign_op_for(
        &mut store,
        &machine.host_id,
        child,
        "agent.paired.end",
        args,
        &jti,
        now,
        60,
    )?;
    Ok(Prepared {
        message_id: jti,
        host_id: machine.host_id.clone(),
        host_key: machine.host_key.clone(),
        kid,
        payload,
        sig,
    })
}

/// What a status request for message `id` of `session` should consult.
pub enum Lookup {
    /// A message `session` received: this host's own inbox record.
    Received { state: String, source: String },
    /// A message `session` sent: ask its recipient host with `query`, which is
    /// `None`, for the reason in `unavailable`, when it cannot be asked.
    /// `answered` is this host's own inbox state for a same-host message
    /// signed with a replaced key.
    Sent {
        row: Box<SendRow>,
        query: Option<Prepared>,
        unavailable: &'static str,
        answered: Option<String>,
    },
}

/// The recipient host only answers about messages from the key that asks.
pub const PREVIOUS_AGENT_KEY: &str = "This message was signed with this machine's previous agent key, so its status can no longer be checked. If it still matters, send it again with a new idempotency_key.";

pub fn lookup(dir: &Path, session: &str, id: &str, now: i64) -> Result<Option<Lookup>> {
    let mut store = open(dir)?;
    if let Some(row) = store.send_by_id(session, id)? {
        let route = if payload_field(&row.payload, "/op").as_deref() == Some("agent.paired.message")
        {
            store
                .paired_machine(&row.host_id)?
                .map(|m| (m.host_id, m.host_key, m.label))
        } else {
            store.target(&row.target)?
        };
        let mut unavailable =
            "the recipient is no longer paired with the host this message went to";
        let mut answered = None;
        let query = match route {
            _ if store.local_agent_key_id()?.as_deref() != Some(row.kid.as_str()) => {
                unavailable = PREVIOUS_AGENT_KEY;
                if row.host_id == store.host_id()?
                    && payload_field(&row.payload, "/op").as_deref() == Some("agent.message")
                {
                    let jti = payload_field(&row.payload, "/jti")
                        .context("stored envelope has no operation id")?;
                    answered = Some(store.inbox_state(&row.kid, &row.target, &jti, None)?);
                }
                None
            }
            Some((host_id, host_key, _))
                if host_id == row.host_id && !store.machine_unpaired(&host_id)? =>
            {
                Some(status_query(&mut store, &row, host_key, now)?)
            }
            _ => None,
        };
        return Ok(Some(Lookup::Sent {
            row: Box::new(row),
            query,
            unavailable,
            answered,
        }));
    }
    Ok(store
        .inbox_received(session, id)?
        .map(|(state, source)| Lookup::Received { state, source }))
}

/// A sent message's state: fresh from the recipient host's signed answer, or
/// the last one it vouched for with the reason no fresh answer was had.
pub struct SentStatus {
    pub state: String,
    pub checked_at: Option<i64>,
    pub unavailable: Option<String>,
}

/// Apply the answer to a [`Lookup::Sent`] query. `answer` is what the private
/// channel accepted (pinned host key, exactly this query's bytes), or why there
/// is none. The result is the state as stored afterwards, so a
/// slower answer to an earlier query reports what a later one established.
/// `absent` is reported but never stored: it does not undo an admission the
/// host signed earlier.
pub fn after_query(
    dir: &Path,
    row: SendRow,
    answer: Result<(String, Option<String>)>,
    now: i64,
) -> Result<SentStatus> {
    let reason = match answer {
        Ok((status, Some(state))) if status == "executed" => match state.as_str() {
            "absent" => {
                return Ok(SentStatus {
                    state,
                    checked_at: Some(now),
                    unavailable: None,
                })
            }
            known if ADMITTED.contains(&known) || known == "revoked" || known == "expired" => {
                let stored = record(&mut open(dir)?, &row, known, now)?;
                return Ok(SentStatus {
                    state: shown(stored.state),
                    checked_at: stored.checked_at,
                    unavailable: None,
                });
            }
            other => format!("unrecognized recipient state `{other}`"),
        },
        Ok((status, detail)) => format!(
            "the recipient host answered `{status}`{}",
            detail.map(|d| format!(": {d}")).unwrap_or_default()
        ),
        Err(error) => format!("{error:#}"),
    };
    Ok(SentStatus {
        state: shown(row.state),
        checked_at: row.checked_at,
        unavailable: Some(reason),
    })
}

/// Whether `source` is a session registered with the local host right now: the
/// managed registration, not a label the caller supplies.
pub async fn source_registered(dir: &Path, source: &str) -> Result<bool> {
    Ok(registered_agent(dir, source).await?.is_some())
}

/// The agent kind of a session registered with the local host, from its live
/// registration (`None` when it is not running here).
pub async fn registered_agent(
    dir: &Path,
    session: &str,
) -> Result<Option<conversations_core::AgentKind>> {
    Ok(registered_session(dir, session)
        .await?
        .map(|s| s.registration.launch.agent))
}

/// Resolve registration and native identity together through the owner socket.
pub async fn registered_session(
    dir: &Path,
    session: &str,
) -> Result<Option<super::protocol::SessionStatus>> {
    Ok(registered_sessions(dir)
        .await?
        .into_iter()
        .find(|s| s.registration.launch.id == session))
}

pub async fn registered_sessions(dir: &Path) -> Result<Vec<super::protocol::SessionStatus>> {
    use super::protocol::{ClientMessage, ServerMessage};
    match super::request(dir, ClientMessage::Status)
        .await
        .context("the local Conversations host is not reachable")?
    {
        ServerMessage::Status { sessions, .. } => Ok(sessions),
        ServerMessage::Error { message } => bail!("{message}"),
        _ => bail!("unexpected answer from the local host"),
    }
}

/// Ask the local host (over its owner-only socket) to start a handoff child.
#[allow(clippy::too_many_arguments)]
pub async fn local_handoff(
    dir: &Path,
    source: &str,
    idem: &str,
    brief: &str,
    agent: Option<conversations_core::AgentKind>,
    model: Option<String>,
    variant: Option<String>,
    project_id: Option<String>,
    inherit_project: bool,
) -> Result<serde_json::Value> {
    use super::protocol::{ClientMessage, ServerMessage};
    if inherit_project || project_id.is_some() {
        match super::request(dir, ClientMessage::Status)
            .await
            .context("the local Conversations host is not reachable")?
        {
            ServerMessage::Status {
                handoff_projects: true,
                ..
            } => {}
            ServerMessage::Status { .. } => bail!(
                "restart or upgrade the Conversations host onto the updated CLI to assign handoff sessions to projects"
            ),
            ServerMessage::Error { message } => bail!("{message}"),
            _ => bail!("unexpected answer from the local host"),
        }
    }
    let reply = super::request(
        dir,
        ClientMessage::Handoff {
            source: source.into(),
            idempotency_key: idem.into(),
            brief: brief.into(),
            agent,
            model: model.clone(),
            variant: variant.clone(),
            project_id,
            inherit_project,
        },
    )
    .await?;
    match reply {
        ServerMessage::HandoffResult {
            session_id,
            state,
            error,
            project_id,
        } => Ok(serde_json::json!({
            "session_id": session_id,
            "source_session_id": source,
            "status": state,
            "error": error,
            "dispatched": true,
            "model": model,
            "variant": variant,
            "project_id": project_id,
        })),
        ServerMessage::Error { message } => bail!("{message}"),
        _ => bail!("unexpected answer from the local host"),
    }
}

pub fn iso(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|t| t.to_rfc3339())
        .unwrap_or_default()
}
