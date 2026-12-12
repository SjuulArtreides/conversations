//! Pairing the owner's own machines.
//!
//! Every host signs a machine card with its identity key: the agent key it
//! signs operations with, and its name. It presents the card when it attaches
//! to the relay, which lists it, opaque, to the same account. A card grants
//! nothing. Pairing does: the owner either compares the other machine's
//! fingerprint here and approves it (`conversations machine pair`, or the
//! local page), or signs `machine.pair` from a key that already has full
//! control on this machine. A paired machine's agent key is then an owner
//! credential with full control here, host-wide, for every session including
//! future ones.
//!
//! Pairing spreads: a machine that pairs a new machine passes the new card to
//! every machine already paired with it, and theirs to the new one, by signing
//! `machine.pair` with the full control it holds there. Unpairing revokes the
//! other machine's credential here and asks that machine to revoke this one.

use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use conversations_core::host_relay::{MachineCard, Signed, HOST_DOMAIN};
use ring::signature;
use serde::Serialize;

use super::authz::{
    self,
    envelope::{key_id, HOST_SCOPE},
    store::{now_secs, PairedMachine, RefusedMachine, Revocation, Store},
};

/// A machine card whose signature was checked against its identity key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub agent_key: Vec<u8>,
    pub label: String,
    /// Terminal representation of the signed label, before storage normalization.
    pub display_label: String,
    /// The signed card as presented, to pass on unchanged.
    pub signed: Signed,
}

/// This machine's name: the computer's own name, else its host name.
pub fn machine_name() -> String {
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let name = if cfg!(target_os = "macos") {
        run("scutil", &["--get", "ComputerName"])
    } else {
        None
    }
    .or_else(|| run("hostname", &[]))
    .unwrap_or_default();
    authz::store::machine_label(name.trim_end_matches(".local"))
}

/// This machine's card, signed by its identity key.
pub fn card(dir: &Path) -> Result<Signed> {
    authz::ensure_dir(dir)?;
    let mut store = Store::open(dir)?;
    let host = store.host_id()?;
    let (_, agent) = store.agent_key()?;
    authz::attest::sign_value(
        &mut store,
        &MachineCard {
            v: 1,
            typ: "machine_card".into(),
            host,
            agent_key: B64.encode(agent),
            label: machine_name(),
        },
    )
}

/// Check `signed` against the identity key `host_key` the caller trusts.
pub fn verify_card(host_key: &[u8], signed: &Signed) -> Result<Card> {
    ensure!(host_key.len() == 32, "machine identity keys are Ed25519");
    let payload = B64
        .decode(&signed.p)
        .context("machine card is not base64url")?;
    let sig = B64
        .decode(&signed.s)
        .context("machine card is not base64url")?;
    let mut message = HOST_DOMAIN.to_vec();
    message.extend_from_slice(&payload);
    signature::UnparsedPublicKey::new(&signature::ED25519, host_key)
        .verify(&message, &sig)
        .map_err(|_| anyhow::anyhow!("machine card is not signed by that machine"))?;
    let card: MachineCard =
        serde_json::from_slice(&payload).context("machine card is malformed")?;
    let host_id = key_id(host_key);
    ensure!(
        card.v == 1 && card.typ == "machine_card" && card.host == host_id,
        "machine card is for another machine"
    );
    let agent_key = B64
        .decode(&card.agent_key)
        .ok()
        .filter(|k| k.len() == 32)
        .context("machine card names no Ed25519 agent key")?;
    Ok(Card {
        host_id,
        host_key: host_key.to_vec(),
        agent_key,
        label: authz::store::machine_label(&card.label),
        display_label: super::untrusted::label(&card.label),
        signed: signed.clone(),
    })
}

/// What a person compares between two machines: the first 20 characters of
/// the host id (120 bits) in groups of four.
pub fn fingerprint(host_id: &str) -> String {
    host_id
        .chars()
        .take(20)
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// The paired machine referenced by `needle`: a label, a full host id or a
/// fingerprint as [`fingerprint`] renders it. An ambiguous label lists the
/// candidate labels and fingerprints so the caller can disambiguate.
pub fn resolve_paired_machine(dir: &Path, needle: &str) -> Result<PairedMachine> {
    let needle = needle.trim();
    ensure!(!needle.is_empty(), "machine must not be empty");
    let paired = Store::open(dir)?.paired_machines()?;
    ensure!(!paired.is_empty(), "no paired machines on this host");
    let normalised_needle = needle.to_ascii_lowercase();
    let same_fingerprint = |machine: &PairedMachine| -> bool {
        fingerprint(&machine.host_id).eq_ignore_ascii_case(needle)
            || machine
                .host_id
                .get(..20)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle))
    };
    if let Some(exact) = paired.iter().find(|m| m.host_id == needle) {
        return Ok(exact.clone());
    }
    if let Some(by_fingerprint) = paired.iter().find(|m| same_fingerprint(m)) {
        return Ok(by_fingerprint.clone());
    }
    let label_matches: Vec<&PairedMachine> = paired
        .iter()
        .filter(|m| m.label.eq_ignore_ascii_case(&normalised_needle))
        .collect();
    if label_matches.len() == 1 {
        return Ok(label_matches[0].clone());
    }
    if label_matches.len() > 1 {
        let listed = label_matches
            .iter()
            .map(|m| format!("{} ({})", m.label, fingerprint(&m.host_id)))
            .collect::<Vec<_>>()
            .join(", ");
        bail!("more than one paired machine shares that label; pass a fingerprint instead. Candidates: {listed}");
    }
    let listed = paired
        .iter()
        .map(|m| format!("{} ({})", m.label, fingerprint(&m.host_id)))
        .collect::<Vec<_>>()
        .join(", ");
    bail!("no paired machine matches `{needle}`; paired machines: {listed}")
}

/// The server this host talks to, and how it signs in there.
pub struct Net<'a> {
    pub http: &'a reqwest::Client,
    pub server: &'a str,
    pub cookie: Option<&'a str>,
}

/// One machine the account has attached right now, as this host sees it.
#[derive(Debug, Clone, Serialize)]
pub struct Listed {
    pub host_id: String,
    pub fingerprint: String,
    pub label: String,
    pub this_machine: bool,
    pub paired: bool,
    pub approver: Option<String>,
    /// `true` when the exact identity key was permanently refused here from a
    /// startup prompt. `machine pair` clears it.
    #[serde(default)]
    pub refused: bool,
    #[serde(skip)]
    pub card: Option<Card>,
}

/// The account's attached machines with a valid card (cards that do not verify
/// against the listed identity key are left out), plus the paired ones that
/// are offline.
pub async fn account_machines(net: &Net<'_>, dir: &Path) -> Result<Vec<Listed>> {
    #[derive(serde::Deserialize)]
    struct Listing {
        hosts: Vec<Attached>,
    }
    #[derive(serde::Deserialize)]
    struct Attached {
        id: String,
        key: String,
        card: Option<Signed>,
    }
    let mut request = net.http.get(format!("{}/api/host-relay", net.server));
    if let Some(cookie) = net.cookie {
        request = request.header(reqwest::header::COOKIE, cookie);
    }
    let listing: Listing = request
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let (own, paired, refused) = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(
            move || -> Result<(String, Vec<PairedMachine>, Vec<RefusedMachine>)> {
                authz::ensure_dir(&dir)?;
                let mut store = Store::open(&dir)?;
                Ok((
                    store.host_id()?,
                    store.paired_machines()?,
                    store.refused_machines()?,
                ))
            },
        )
        .await??
    };
    let mut machines: Vec<Listed> = listing
        .hosts
        .into_iter()
        .filter_map(|host| {
            let key = B64.decode(&host.key).ok()?;
            let card = verify_card(&key, host.card.as_ref()?).ok()?;
            (card.host_id == host.id).then(|| Listed {
                fingerprint: fingerprint(&card.host_id),
                this_machine: card.host_id == own,
                approver: paired
                    .iter()
                    .find(|m| m.host_id == card.host_id)
                    .and_then(|m| m.approver.clone()),
                paired: paired.iter().any(|m| m.host_id == card.host_id),
                refused: refused.iter().any(|m| m.host_id == card.host_id),
                host_id: card.host_id.clone(),
                label: card.label.clone(),
                card: Some(card),
            })
        })
        .collect();
    for machine in paired {
        if !machines.iter().any(|m| m.host_id == machine.host_id) {
            machines.push(Listed {
                fingerprint: fingerprint(&machine.host_id),
                host_id: machine.host_id,
                label: machine.label,
                this_machine: false,
                paired: true,
                approver: machine.approver,
                refused: false,
                card: None,
            });
        }
    }
    // Refused-but-offline machines: the server did not list them and they are
    // not paired, so they would otherwise be invisible to `machine list`.
    for machine in refused {
        if !machines.iter().any(|m| m.host_id == machine.host_id) {
            machines.push(Listed {
                fingerprint: fingerprint(&machine.host_id),
                host_id: machine.host_id,
                label: machine.label,
                this_machine: false,
                paired: false,
                approver: None,
                refused: true,
                card: None,
            });
        }
    }
    machines.sort_by(|a, b| {
        (!a.this_machine, &a.label, &a.host_id).cmp(&(!b.this_machine, &b.label, &b.host_id))
    });
    Ok(machines)
}

/// Pair `card` here (its identity key is already trusted by the caller). A
/// matching permanent refusal (bound to the same identity key) is cleared: an
/// explicit pair always wins.
pub fn pair_card(dir: &Path, card: &Card) -> Result<String> {
    authz::ensure_dir(dir)?;
    let mut store = Store::open(dir)?;
    let cred = store.pair_machine(&card.host_key, &card.agent_key, &card.label, now_secs())?;
    store.clear_machine_refusal(&card.host_id)?;
    Ok(cred)
}

/// Pair the listed machine `host_id` after its owner compared its fingerprint,
/// then pass the pairing on to the machines already paired here.
pub async fn pair_listed(net: &Net<'_>, dir: &Path, host_id: &str) -> Result<PairOutcome> {
    let listed = account_machines(net, dir).await?;
    let machine = listed
        .into_iter()
        .find(|m| m.host_id == host_id || m.fingerprint == host_id)
        .context("that machine is not online on this account")?;
    ensure!(!machine.this_machine, "that is this machine");
    let card = machine
        .card
        .context("that machine is not online on this account")?;
    let credential = {
        let (dir, card) = (dir.to_path_buf(), card.clone());
        tokio::task::spawn_blocking(move || pair_card(&dir, &card)).await??
    };
    let spread = after_owner_pairing(net, dir, &card).await;
    Ok(PairOutcome {
        credential,
        label: card.label,
        spread,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct PairOutcome {
    pub credential: String,
    pub label: String,
    /// What each other machine said when the pairing was passed on.
    pub spread: Vec<Spread>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Spread {
    pub machine: String,
    pub outcome: String,
}

/// After the owner paired `new` here: introduce this machine to `new` (so a
/// `new` that already paired this machine passes its own machines on), then
/// pass the pairing on to the machines paired here.
pub async fn after_owner_pairing(net: &Net<'_>, dir: &Path, new: &Card) -> Vec<Spread> {
    if let Err(error) = super::vouch_send::resync(dir, Some(&new.host_id)) {
        eprintln!("Browser vouch resync: {error:#}");
    }
    let introduced = match own_card(dir) {
        Ok(own) => send_pair(net, dir, &new.host_key, &own).await,
        Err(error) => format!("unreachable: {error:#}"),
    };
    let mut results = vec![Spread {
        machine: format!("{} learns this machine", new.label),
        outcome: introduced,
    }];
    results.extend(spread(net, dir, new).await);
    results
}

/// This machine's own card, verified like any other.
fn own_card(dir: &Path) -> Result<Card> {
    let signed = card(dir)?;
    let key = Store::open(dir)?.host_public_key()?;
    verify_card(&key, &signed)
}

/// Pass a new pairing on: tell every other paired machine about `new`, and
/// `new` about each of them. Each side checks the card itself and accepts it
/// only because this machine has full control there. Best effort: a machine
/// that is offline is reported and can be paired again later.
pub async fn spread(net: &Net<'_>, dir: &Path, new: &Card) -> Vec<Spread> {
    let others: Vec<PairedMachine> = {
        let dir = dir.to_path_buf();
        match tokio::task::spawn_blocking(move || Store::open(&dir)?.paired_machines()).await {
            Ok(Ok(machines)) => machines,
            _ => return Vec::new(),
        }
    };
    let cards: Vec<Listed> = account_machines(net, dir).await.unwrap_or_default();
    let mut results = Vec::new();
    for other in others.iter().filter(|m| m.host_id != new.host_id) {
        // `other` learns about `new`.
        let outcome = send_pair(net, dir, &other.host_key, new).await;
        results.push(Spread {
            machine: format!("{} learns {}", other.label, new.label),
            outcome,
        });
        // `new` learns about `other`, from the card `other` presents now.
        let Some(card) = cards
            .iter()
            .find(|m| m.host_id == other.host_id)
            .and_then(|m| m.card.clone())
            .filter(|c| c.host_key == other.host_key)
        else {
            results.push(Spread {
                machine: format!("{} learns {}", new.label, other.label),
                outcome: "offline".into(),
            });
            continue;
        };
        let outcome = send_pair(net, dir, &new.host_key, &card).await;
        results.push(Spread {
            machine: format!("{} learns {}", new.label, other.label),
            outcome,
        });
    }
    results
}

async fn send_pair(net: &Net<'_>, dir: &Path, to: &[u8], card: &Card) -> String {
    let args = serde_json::json!({
        "host_key": B64.encode(&card.host_key),
        "card": card.signed,
    });
    match send(net, dir, to, HOST_SCOPE, "machine.pair", args, 60).await {
        Ok((status, _)) => status,
        Err(error) => format!("unreachable: {error:#}"),
    }
}

/// Sign `op` for the machine with identity key `to` and send it on a private
/// channel. Returns that machine's signed `(status, detail)`.
pub async fn send(
    net: &Net<'_>,
    dir: &Path,
    to: &[u8],
    sess: &str,
    op: &str,
    args: serde_json::Value,
    lifetime: i64,
) -> Result<(String, Option<String>)> {
    let prepared = {
        let (dir, to, sess, op) = (
            dir.to_path_buf(),
            to.to_vec(),
            sess.to_owned(),
            op.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            super::agent_link::prepare_op(&dir, &to, &sess, &op, args, lifetime)
        })
        .await??
    };
    let origin = reqwest::Url::parse(net.server)?;
    let relay = super::private_peer::Relay {
        http: net.http,
        origin: &origin,
        cookie: net.cookie,
    };
    let transport = super::settings::Settings::load(dir)?.transport;
    super::private_peer::exchange(&relay, dir, &prepared, &transport).await
}

/// Page through the directory using only the local pairing for identity.
pub(crate) async fn discover_sessions(
    relay: &super::private_peer::Relay<'_>,
    dir: &Path,
    machine: &PairedMachine,
    source: &str,
) -> Result<Vec<serde_json::Value>> {
    use conversations_core::private_channel::ReplyBody;
    use serde_json::json;

    let transport = super::settings::Settings::load(dir)?.transport;
    let mut after: Option<String> = None;
    let mut rows = Vec::new();
    let fingerprint = fingerprint(&machine.host_id);
    loop {
        ensure!(
            Store::open(dir)?.paired_machine(&machine.host_id)?.as_ref() == Some(machine),
            "machine pairing changed during discovery"
        );
        let prepared = super::agent_link::prepare_op(
            dir,
            &machine.host_key,
            HOST_SCOPE,
            "agent.sessions.list",
            json!({ "source": source, "after": after }),
            30,
        )?;
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            super::private_peer::exchange_statement(relay, dir, &prepared, &transport),
        )
        .await
        .context("paired machine did not answer within 10 seconds")??;
        ensure!(
            Store::open(dir)?.paired_machine(&machine.host_id)?.as_ref() == Some(machine),
            "machine pairing changed during discovery"
        );
        ensure!(
            reply.status == "executed",
            "paired machine refused discovery"
        );
        let Some(ReplyBody::PairedSessions {
            sessions,
            next,
            owner_email,
        }) = reply.body
        else {
            bail!("paired machine did not return a session directory");
        };
        rows.extend(sessions.into_iter().map(|session| {
            json!({
                "session_id": session.id,
                "title": session.title,
                "agent": session.agent,
                "owner": "you",
                "owner_email": owner_email,
                "last_seen_at": session.last_activity,
                "connected": session.running,
                "cwd": session.cwd,
                "machine": { "label": machine.label, "fingerprint": fingerprint },
            })
        }));
        match next {
            Some(cursor) => {
                ensure!(
                    after.as_ref() != Some(&cursor),
                    "paired machine repeated a directory cursor"
                );
                after = Some(cursor);
            }
            None => return Ok(rows),
        }
    }
}

/// Whether a remote project host is one of the owner's own paired machines or
/// a colleague's host pinned locally for read-only MCP search in one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteProjectTarget {
    pub(crate) host_id: String,
    pub(crate) host_key: Vec<u8>,
    pub(crate) label: String,
    pub(crate) is_colleague: bool,
}

/// Shared context for querying a remote host's sessions within one project.
pub(crate) struct PairedProjectContext<'a> {
    pub(crate) relay: &'a super::private_peer::Relay<'a>,
    pub(crate) dir: &'a Path,
    pub(crate) target: &'a RemoteProjectTarget,
    pub(crate) source: &'a str,
    pub(crate) project_id: &'a str,
}

impl<'a> PairedProjectContext<'a> {
    fn channel_auth(&self) -> super::private_peer::ChannelAuth<'a> {
        if self.target.is_colleague {
            super::private_peer::ChannelAuth::ProjectPeer {
                source: self.source,
                project_id: self.project_id,
            }
        } else {
            super::private_peer::ChannelAuth::PairedMachine {
                source: self.source,
            }
        }
    }
}

/// Discover sessions belonging to `ctx.project_id` on an already-open private
/// channel to a paired machine.
async fn discover_project_sessions_on_channel(
    channel: &mut super::private_peer::PeerChannel,
    ctx: &PairedProjectContext<'_>,
) -> Result<Vec<conversations_core::private_channel::SessionEntry>> {
    use conversations_core::private_channel::{ReplyBody, MAX_SESSION_PAGE};
    use serde_json::json;

    const MAX_PAGES: usize = 40;
    let mut after: Option<String> = None;
    let mut matched = Vec::new();
    for _ in 0..MAX_PAGES {
        let prepared = super::agent_link::prepare_op(
            ctx.dir,
            &ctx.target.host_key,
            HOST_SCOPE,
            "sessions.list",
            json!({ "after": after, "limit": MAX_SESSION_PAGE, "projects": true }),
            30,
        )?;
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            channel.call(ctx.dir, &prepared, ctx.channel_auth()),
        )
        .await
        .context("paired machine did not answer within 10 seconds")??;
        ensure!(
            reply.status == "executed",
            "paired machine refused project session listing"
        );
        let Some(ReplyBody::Sessions { sessions, next }) = reply.body else {
            bail!("paired machine did not return a session list");
        };
        for session in sessions.into_iter().take(MAX_SESSION_PAGE as usize) {
            if session.project_id.as_deref() == Some(ctx.project_id) {
                matched.push(session);
            }
        }
        match next {
            Some(cursor) => {
                ensure!(
                    after.as_ref() != Some(&cursor),
                    "paired machine repeated a session list cursor"
                );
                after = Some(cursor);
            }
            None => return Ok(matched),
        }
    }
    Ok(matched)
}

/// Discover sessions belonging to `ctx.project_id` on a paired machine over one
/// encrypted private channel, enforcing active pairing and caller safety.
pub(crate) async fn discover_project_sessions(
    ctx: &PairedProjectContext<'_>,
) -> Result<Vec<conversations_core::private_channel::SessionEntry>> {
    let transport = super::settings::Settings::load(ctx.dir)?.transport;
    let mut channel = super::private_peer::PeerChannel::open(
        ctx.relay,
        ctx.dir,
        &ctx.target.host_id,
        &ctx.target.host_key,
        &transport,
    )
    .await?;
    let outcome = discover_project_sessions_on_channel(&mut channel, ctx).await;
    channel.close().await;
    outcome
}

/// Read bounded transcript messages from `session_id` on a paired machine over
/// one encrypted private channel, verifying first that `session_id` belongs to
/// `ctx.project_id` on that host.
pub(crate) async fn read_paired_project_session(
    ctx: &PairedProjectContext<'_>,
    session_id: &str,
    after_seq: Option<u64>,
    limit: usize,
) -> Result<
    Option<(
        conversations_core::private_channel::SessionEntry,
        super::history::MessagesSlice,
    )>,
> {
    use conversations_core::private_channel::{ReplyBody, MAX_DIGEST_PAGE, MAX_HISTORY_PAGE};
    use serde_json::json;

    let transport = super::settings::Settings::load(ctx.dir)?.transport;
    let mut channel = super::private_peer::PeerChannel::open(
        ctx.relay,
        ctx.dir,
        &ctx.target.host_id,
        &ctx.target.host_key,
        &transport,
    )
    .await?;
    let outcome = async {
        let project_sessions = discover_project_sessions_on_channel(&mut channel, ctx).await?;
        let Some(entry) = project_sessions.into_iter().find(|s| s.id == session_id) else {
            return Ok(None);
        };
        let target_limit = limit.clamp(1, 50);

        let (mut fetch_after, has_earlier, total_messages) = match after_seq {
            Some(a) => {
                // Forward read: one lightweight 1-item digest checks whether any
                // message exists at or before `a` without walking the full history.
                let has_earlier = if a == 0 || entry.messages == 0 {
                    false
                } else {
                    let prepared = super::agent_link::prepare_op(
                        ctx.dir,
                        &ctx.target.host_key,
                        session_id,
                        "history.get",
                        json!({
                            "session": session_id,
                            "after": 0,
                            "limit": 1,
                            "digest": true
                        }),
                        30,
                    )?;
                    let reply = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        channel.call(ctx.dir, &prepared, ctx.channel_auth()),
                    )
                    .await
                    .context("paired machine did not answer within 10 seconds")??;
                    ensure!(
                        reply.status == "executed",
                        "paired machine refused history read"
                    );
                    let Some(ReplyBody::History { items, .. }) = reply.body else {
                        bail!("paired machine did not return history items");
                    };
                    items.first().is_some_and(|item| item.seq <= a)
                };
                (a, has_earlier, entry.messages)
            }
            None => {
                // Tail read: walk lightweight digest pages under an overall deadline
                // to find the exact starting sequence number for the latest messages.
                const MAX_DIGEST_PAGES: usize = 400;
                let digest_deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
                let mut seqs: Vec<u64> = Vec::new();
                let mut digest_after: u64 = 0;
                let mut hit_cap = false;
                for page in 0..MAX_DIGEST_PAGES {
                    ensure!(
                        std::time::Instant::now() < digest_deadline,
                        "paired session history took too long to scan for tail read; pass after_seq to page forward"
                    );
                    let prepared = super::agent_link::prepare_op(
                        ctx.dir,
                        &ctx.target.host_key,
                        session_id,
                        "history.get",
                        json!({
                            "session": session_id,
                            "after": digest_after,
                            "limit": MAX_DIGEST_PAGE,
                            "digest": true
                        }),
                        30,
                    )?;
                    let reply = tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        channel.call(ctx.dir, &prepared, ctx.channel_auth()),
                    )
                    .await
                    .context("paired machine did not answer within 10 seconds")??;
                    ensure!(
                        reply.status == "executed",
                        "paired machine refused history read"
                    );
                    let Some(ReplyBody::History { items, next }) = reply.body else {
                        bail!("paired machine did not return history items");
                    };
                    for item in items.into_iter().take(MAX_DIGEST_PAGE as usize) {
                        seqs.push(item.seq);
                    }
                    match next {
                        Some(cursor) if cursor > digest_after => {
                            if page + 1 == MAX_DIGEST_PAGES {
                                hit_cap = true;
                                break;
                            }
                            digest_after = cursor;
                        }
                        _ => break,
                    }
                }
                ensure!(
                    !hit_cap,
                    "paired session history is too large for a tail read; pass after_seq to page forward"
                );
                let total = (seqs.len() as u64).max(entry.messages);
                if seqs.len() > target_limit {
                    let before_tail = seqs[seqs.len() - target_limit - 1];
                    (before_tail, true, total)
                } else {
                    (0, false, total)
                }
            }
        };

        let mut messages = Vec::with_capacity(target_limit);
        let mut has_more = false;
        while messages.len() < target_limit {
            let chunk =
                u32::try_from((target_limit - messages.len()).min(MAX_HISTORY_PAGE as usize))
                    .unwrap_or(MAX_HISTORY_PAGE);
            let prepared = super::agent_link::prepare_op(
                ctx.dir,
                &ctx.target.host_key,
                session_id,
                "history.get",
                json!({
                    "session": session_id,
                    "after": fetch_after,
                    "limit": chunk,
                    "digest": false
                }),
                30,
            )?;
            let reply = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                channel.call(ctx.dir, &prepared, ctx.channel_auth()),
            )
            .await
            .context("paired machine did not answer within 10 seconds")??;
            ensure!(
                reply.status == "executed",
                "paired machine refused history read"
            );
            let Some(ReplyBody::History { items, next }) = reply.body else {
                bail!("paired machine did not return history items");
            };
            if items.is_empty() {
                has_more = false;
                break;
            }
            let remaining = target_limit.saturating_sub(messages.len());
            let extra_in_page = items.len() > remaining;
            for item in items.into_iter().take(remaining) {
                let seq = item.seq;
                let placeholder = |uuid: String, note: &str| conversations_core::Message {
                    uuid,
                    parent_uuid: None,
                    role: conversations_core::Role::Assistant,
                    kind: conversations_core::MessageKind::Text,
                    model: None,
                    is_sidechain: false,
                    timestamp: None,
                    blocks: vec![conversations_core::ContentBlock::Text {
                        text: note.into(),
                    }],
                    text: note.into(),
                    raw: serde_json::Value::Null,
                    usage: None,
                };
                let msg = match item.message {
                    Some(val) => serde_json::from_value::<conversations_core::Message>(val)
                        .unwrap_or_else(|_| {
                            placeholder(item.uuid, "[message could not be decoded]")
                        }),
                    None => placeholder(item.uuid, "[message exceeded inline transfer size]"),
                };
                messages.push((seq, msg));
            }
            if extra_in_page {
                has_more = true;
                break;
            }
            match next {
                Some(cursor) if cursor > fetch_after => {
                    fetch_after = cursor;
                    has_more = true;
                }
                _ => {
                    has_more = false;
                    break;
                }
            }
        }
        Ok(Some((
            entry,
            super::history::MessagesSlice {
                total_messages,
                items: messages,
                has_more,
                has_earlier,
            },
        )))
    }
    .await;
    channel.close().await;
    outcome
}

/// Full-text search sessions belonging to `ctx.project_id` on a paired machine
/// over one encrypted private channel. Returns `(filter_matched, hits, truncated)`.
pub(crate) async fn search_paired_project_sessions(
    ctx: &PairedProjectContext<'_>,
    query: &str,
    filter_session: Option<&str>,
    limit: usize,
) -> Result<(
    bool,
    Vec<(
        conversations_core::private_channel::SessionEntry,
        conversations_core::private_channel::SearchHit,
    )>,
    bool,
)> {
    use conversations_core::private_channel::{ReplyBody, MAX_SEARCH_HITS, MAX_SEARCH_QUERY};
    use serde_json::json;

    const MAX_SEARCHED_SESSIONS: usize = 50;
    const SEARCH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(25);
    ensure!(
        query.len() <= MAX_SEARCH_QUERY,
        "search query exceeds maximum length ({MAX_SEARCH_QUERY} bytes)"
    );
    let transport = super::settings::Settings::load(ctx.dir)?.transport;
    let mut channel = super::private_peer::PeerChannel::open(
        ctx.relay,
        ctx.dir,
        &ctx.target.host_id,
        &ctx.target.host_key,
        &transport,
    )
    .await?;
    let outcome = async {
        let deadline = std::time::Instant::now() + SEARCH_DEADLINE;
        let project_sessions = discover_project_sessions_on_channel(&mut channel, ctx).await?;
        let mut remote_truncated = false;
        let targets: Vec<_> = match filter_session {
            Some(sid) => project_sessions
                .into_iter()
                .filter(|s| s.id == sid)
                .collect(),
            None => {
                if project_sessions.len() > MAX_SEARCHED_SESSIONS {
                    remote_truncated = true;
                }
                project_sessions
                    .into_iter()
                    .take(MAX_SEARCHED_SESSIONS)
                    .collect()
            }
        };
        let found_filter = filter_session.is_none() || !targets.is_empty();
        if targets.is_empty() {
            return Ok((found_filter, Vec::new(), remote_truncated));
        }
        let per_session_limit =
            u32::try_from(limit.clamp(1, MAX_SEARCH_HITS as usize)).unwrap_or(MAX_SEARCH_HITS);
        let mut hits = Vec::new();
        for entry in targets {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                remote_truncated = true;
                break;
            };
            let step_timeout = remaining.min(std::time::Duration::from_secs(10));
            let prepared = super::agent_link::prepare_op(
                ctx.dir,
                &ctx.target.host_key,
                &entry.id,
                "history.search",
                json!({ "session": entry.id, "query": query, "limit": per_session_limit }),
                30,
            )?;
            let reply = tokio::time::timeout(
                step_timeout,
                channel.call(ctx.dir, &prepared, ctx.channel_auth()),
            )
            .await
            .context("paired machine search timed out")??;
            ensure!(
                reply.status == "executed",
                "paired machine refused project history search"
            );
            let Some(ReplyBody::Search { hits: session_hits }) = reply.body else {
                bail!("paired machine did not return search hits");
            };
            let cap = per_session_limit as usize;
            if session_hits.len() > cap {
                remote_truncated = true;
            }
            for hit in session_hits.into_iter().take(cap) {
                hits.push((entry.clone(), hit));
            }
            if hits.len() >= limit {
                remote_truncated = true;
                break;
            }
        }
        Ok((found_filter, hits, remote_truncated))
    }
    .await;
    channel.close().await;
    outcome
}

/// What unpairing did here and on the other machine.
#[derive(Debug)]
pub struct Unpaired {
    pub label: String,
    pub revoked: Revocation,
    /// The other machine's answer, or why it could not be asked.
    pub other: std::result::Result<String, String>,
}

/// Unpair `host_id` here (revoking its credential at once), then ask it to
/// drop this machine too while this machine can still reach it.
#[cfg(test)]
pub async fn unpair(net: &Net<'_>, dir: &Path, host_id: &str) -> Result<Unpaired> {
    let (machine, expected) = unpair_preview(dir, host_id)?;
    unpair_confirmed(net, dir, machine, expected).await
}

pub fn unpair_preview(dir: &Path, host_id: &str) -> Result<(PairedMachine, Vec<String>)> {
    let mut store = Store::open(dir)?;
    let machine = store
        .paired_machines()?
        .into_iter()
        .find(|m| m.host_id == host_id || fingerprint(&m.host_id) == host_id)
        .context("that machine is not paired here")?;
    let preview = store.unpair_preview(&machine.host_id)?;
    Ok((machine, preview))
}

pub async fn unpair_confirmed(
    net: &Net<'_>,
    dir: &Path,
    machine: PairedMachine,
    expected: Vec<String>,
) -> Result<Unpaired> {
    let revoked = {
        let (dir, host_id) = (dir.to_path_buf(), machine.host_id.clone());
        tokio::task::spawn_blocking(move || {
            Store::open(&dir)?
                .unpair_machine_confirmed(&host_id, now_secs(), Some(&expected))?
                .context("machine is no longer paired")
        })
        .await??
    };
    let _ = super::request(dir, super::ClientMessage::AuthorityChanged).await;
    let other = match send(
        net,
        dir,
        &machine.host_key,
        HOST_SCOPE,
        "machine.unpair",
        serde_json::json!({}),
        60,
    )
    .await
    {
        Ok((status, _)) => Ok(status),
        Err(error) => Err(format!("{error:#}")),
    };
    Ok(Unpaired {
        label: machine.label,
        revoked,
        other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::local_host::authz;
    use conversations_core::host_relay::Signed;

    /// `pair_card` is the single shared code path every pair caller goes
    /// through; it clears any permanent refusal for the same identity key so
    /// `machine pair <fingerprint>` always recovers the owner.
    #[test]
    fn pair_card_clears_a_permanent_refusal_for_the_same_identity_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        authz::ensure_dir(dir.path()).unwrap();
        let other_host = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[11u8; 32]).unwrap();
        let other_host_public = ring::signature::KeyPair::public_key(&other_host)
            .as_ref()
            .to_vec();
        let other_agent =
            ring::signature::Ed25519KeyPair::from_seed_unchecked(&[22u8; 32]).unwrap();
        let other_agent_public = ring::signature::KeyPair::public_key(&other_agent)
            .as_ref()
            .to_vec();
        let host_id = authz::envelope::key_id(&other_host_public);
        {
            let mut store = authz::store::Store::open(dir.path()).unwrap();
            store
                .refuse_machine(&other_host_public, "Coder", authz::store::now_secs())
                .unwrap();
            assert_eq!(store.refused_machines().unwrap().len(), 1);
        }
        let card = Card {
            host_id: host_id.clone(),
            host_key: other_host_public,
            agent_key: other_agent_public,
            label: "Coder".into(),
            display_label: super::super::untrusted::label("Coder"),
            signed: Signed {
                p: String::new(),
                s: String::new(),
            },
        };
        pair_card(dir.path(), &card).unwrap();
        let store = authz::store::Store::open(dir.path()).unwrap();
        assert!(
            store.refused_machines().unwrap().is_empty(),
            "pair_card must clear a matching refusal so recovery is always possible"
        );
        assert!(store
            .paired_machines()
            .unwrap()
            .iter()
            .any(|m| m.host_id == host_id));
    }
}
