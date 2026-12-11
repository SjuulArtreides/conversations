//! Authenticated owner-bound client for MCP messaging tools.

use anyhow::{bail, Context, Result};
use reqwest::{Client, Method, Url};
use serde_json::{json, Value};

use crate::credentials;

#[derive(Debug)]
struct UnknownDirectorySource;

impl std::fmt::Display for UnknownDirectorySource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "The server directory has no record of this session. Pair a machine to discover its private sessions.",
        )
    }
}

impl std::error::Error for UnknownDirectorySource {}

#[derive(Clone)]
pub(crate) struct MessagingClient {
    http: Client,
    origin: Url,
    cookie: Option<String>,
    session: String,
    /// Runtime directory of the local host whose authority database holds this
    /// machine's signing key, pinned recipients and admitted inbox.
    local_dir: std::path::PathBuf,
}

impl MessagingClient {
    /// Identity of THIS session from the local host: its live registration (agent
    /// kind) and the native id bound locally. The server's copy of this mapping is
    /// never consulted: it can differ from what is really running here, and it
    /// would otherwise steer which native session receives a message.
    pub(crate) async fn session_metadata(&self) -> Result<Value> {
        let status = super::local_host::agent_link::registered_session(&self.local_dir, &self.session)
            .await?
            .with_context(|| {
                format!(
                    "session {} is not registered with the local host; start or reopen it in a wrapped terminal on this machine",
                    self.session
                )
            })?;
        anyhow::ensure!(status.native_identity_supported,
            "restart or upgrade the Conversations host onto the updated CLI, then reconnect the Conversations MCP; this host does not support native identity in status");
        Ok(json!({
            "agent": status.registration.launch.agent.as_str(),
            "agent_session_id": status.native_session_id,
        }))
    }

    pub(crate) async fn native_session_id(&self) -> Result<String> {
        let value = self.session_metadata().await?;
        if let Some(native) = value["agent_session_id"]
            .as_str()
            .filter(|id| !id.is_empty())
        {
            return Ok(native.into());
        }
        if value["agent"] == "claude" {
            return Ok(self.session.clone());
        }
        bail!("native session identity is not registered locally yet; open the agent in its wrapped Conversations terminal")
    }

    /// An explicit OpenCode TUI route can identify an otherwise unbound shell
    /// wrapper. The binding is recorded locally and is immutable.
    pub(crate) async fn bind_wrapped_native(&self, native: &str) -> Result<()> {
        anyhow::ensure!(
            !native.is_empty() && native.len() <= 256 && !native.chars().any(char::is_control),
            "invalid native session identity"
        );
        let metadata = self.session_metadata().await?;
        if let Some(existing) = metadata["agent_session_id"]
            .as_str()
            .filter(|id| !id.is_empty())
        {
            anyhow::ensure!(
                existing == native,
                "source already belongs to another native session"
            );
            return Ok(());
        }
        if metadata["agent"] != "zsh" {
            anyhow::ensure!(
                self.native_session_id().await? == native,
                "native session does not match source"
            );
            return Ok(());
        }
        anyhow::ensure!(
            std::env::var("CONVERSATIONS_WRAPPED").as_deref() == Ok(self.session_id()),
            "only the bound terminal can identify its shell agent session"
        );
        self.bind_native_locally(native).await
    }

    /// Caller must hold the source delivery lock and prove that this identity
    /// is the sole loaded thread on that source's owned private Codex endpoint.
    pub(crate) async fn bind_private_codex_native(&self, native: &str) -> Result<()> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(native).is_ok(),
            "invalid private Codex thread identity"
        );
        let metadata = self.session_metadata().await?;
        anyhow::ensure!(
            metadata["agent"] == "codex",
            "private Codex endpoint belongs to a non-Codex source"
        );
        if let Some(existing) = metadata["agent_session_id"]
            .as_str()
            .filter(|id| !id.is_empty())
        {
            anyhow::ensure!(
                existing == native,
                "source already belongs to another native session"
            );
            return Ok(());
        }
        self.bind_native_locally(native).await
    }

    async fn bind_native_locally(&self, native: &str) -> Result<()> {
        let (dir, session, bound) = (
            self.local_dir.clone(),
            self.session.clone(),
            native.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            super::local_host::authz::ensure_dir(&dir)?;
            super::local_host::authz::store::Store::open(&dir)?.bind_native(&session, &bound)
        })
        .await??;
        anyhow::ensure!(
            self.native_session_id().await? == native,
            "native identity did not match after binding"
        );
        Ok(())
    }

    pub(crate) fn server(&self) -> &str {
        self.origin.as_str()
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session
    }

    pub(crate) fn new(server: &str, session: &str) -> Result<Self> {
        Self::with_cookie(server, session, credentials::cookie_for(server))
    }

    pub(crate) fn with_cookie(server: &str, session: &str, cookie: Option<String>) -> Result<Self> {
        let origin = validated_origin(server)?;
        if session.is_empty() {
            bail!("a Conversations session ID is required");
        }
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(35))
            .user_agent(concat!("conversations/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            origin,
            cookie,
            session: session.into(),
            // runtime_for checks the kernel-locked per-server host record before falling back to local_dir().
            local_dir: super::local_host::agent_link::runtime_for(server),
        })
    }

    pub(crate) fn with_local_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.local_dir = dir;
        self
    }

    pub(crate) fn session_url(&self, session: &str, host_id: Option<&str>) -> Result<String> {
        let mut url = self.origin.clone();
        let route = if host_id.is_some() {
            "private"
        } else {
            "sessions"
        };
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid origin"))?
            .extend([route, session]);
        if let Some(host_id) = host_id {
            url.query_pairs_mut().append_pair("host", host_id);
        }
        Ok(url.into())
    }

    /// Messaging authority is local. Sending signs for a recipient this machine
    /// paired by hand, receiving reads the host's own inbox of verified messages,
    /// and a handoff goes over the owner-only host socket. None of these consults
    /// a central inbox, handoff row or account membership. Only read-only peer
    /// discovery combines the existing server directory with verified local
    /// pairing results. Native identity is local only.
    pub(crate) async fn request(
        &self,
        method: Method,
        segments: &[&str],
        body: Option<Value>,
    ) -> Result<Value> {
        match (method.as_str(), segments) {
            ("POST", ["messages"]) => return self.send_signed(body).await,
            ("POST", ["inbox"]) => return self.local_inbox(body).await,
            ("GET", ["messages", id]) => return self.message_status(id).await,
            ("POST", ["end"]) => return self.local_end(body).await,
            ("POST", ["handoffs"]) => return self.local_handoff(body).await,
            ("POST", ["paired-handoffs"]) => return self.remote_handoff(body).await,
            (_, ["handoffs", ..]) => {
                bail!("handoffs are local to this machine and no longer use the server")
            }
            ("GET", ["peers"]) => return self.list_peers().await,
            _ => bail!("this messaging request is not available"),
        }
    }

    async fn list_peers(&self) -> Result<Value> {
        use super::local_host::{agent_link, authz::store::Store, machines, private_peer};

        let central = self.central_directory();
        if !self.local_dir.join("authz.db").is_file() {
            return central.await;
        }
        let registered = agent_link::registered_sessions(&self.local_dir)
            .await
            .unwrap_or_default();
        let owned_source = registered
            .iter()
            .any(|status| status.registration.launch.id == self.session);
        if !owned_source {
            return central.await;
        }
        let store = Store::open(&self.local_dir)?;
        let paired = store.paired_machines()?;
        let mut local: Vec<_> = registered
            .into_iter()
            .filter(|status| {
                let launch = &status.registration.launch;
                launch.id != self.session
                    && (launch.agent != conversations_core::AgentKind::Zsh
                        || status
                            .native_session_id
                            .as_deref()
                            .is_some_and(|native| !native.is_empty()))
            })
            .map(|status| status.registration.launch)
            .collect();
        local.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        if !store
            .paired_tools_allowed(&self.session, super::local_host::authz::store::now_secs())?
        {
            return self.shared_local_directory(store, local);
        }
        if paired.is_empty() && local.is_empty() {
            return central.await;
        }
        let relay = private_peer::Relay {
            http: &self.http,
            origin: &self.origin,
            cookie: self.cookie.as_deref(),
        };
        drop(store);
        let results = futures::future::join_all(paired.iter().map(|machine| {
            machines::discover_sessions(&relay, &self.local_dir, machine, &self.session)
        }));
        let (central, results) = tokio::join!(
            tokio::time::timeout(std::time::Duration::from_secs(10), central),
            results
        );
        let mut directory = match central {
            Ok(Ok(directory)) => directory,
            Ok(Err(error)) if error.is::<UnknownDirectorySource>() => {
                json!({ "sessions": [], "central_status": "source_not_listed" })
            }
            Ok(Err(error)) => json!({ "sessions": [], "central_error": error.to_string() }),
            Err(_) => json!({ "sessions": [], "central_error": "server directory timed out" }),
        };
        let mut store = Store::open(&self.local_dir)?;
        if !store
            .paired_tools_allowed(&self.session, super::local_host::authz::store::now_secs())?
        {
            return self.shared_local_directory(store, local);
        }
        let mut local_rows = self.local_peer_rows(&mut store, local)?;
        let current = store.paired_machines()?;
        let mut reachable = Vec::new();
        let mut unreachable = Vec::new();
        let sessions = directory["sessions"]
            .as_array_mut()
            .expect("directory has a sessions array");
        for (machine, result) in paired.iter().zip(results) {
            let result = result.and_then(|rows| {
                anyhow::ensure!(
                    current.contains(machine),
                    "machine pairing changed during discovery"
                );
                Ok(rows)
            });
            let fingerprint = machines::fingerprint(&machine.host_id);
            match result {
                Ok(rows) => {
                    Store::open(&self.local_dir)?.remember_session_routes(
                        &self.session,
                        &machine.host_id,
                        rows.iter().filter_map(|row| row["session_id"].as_str()),
                    )?;
                    reachable.push(json!({ "label": machine.label, "fingerprint": fingerprint }));
                    sessions.extend(rows);
                }
                Err(error) => unreachable.push(json!({
                    "label": machine.label,
                    "fingerprint": fingerprint,
                    "reason": error.to_string(),
                })),
            }
        }
        if !local_rows.is_empty() {
            let local_ids: std::collections::HashSet<_> = local_rows
                .iter()
                .filter_map(|row| row["session_id"].as_str())
                .collect();
            sessions.retain(|row| {
                row["session_id"]
                    .as_str()
                    .is_none_or(|id| !local_ids.contains(id))
            });
            local_rows.append(sessions);
            *sessions = local_rows;
        }
        directory["reachable_machines"] = json!(reachable);
        directory["unreachable_machines"] = json!(unreachable);
        Ok(directory)
    }

    fn shared_local_directory(
        &self,
        mut store: super::local_host::authz::store::Store,
        local: Vec<super::local_host::protocol::Launch>,
    ) -> Result<Value> {
        let sessions = self.local_peer_rows(&mut store, local)?;
        if sessions.is_empty() {
            bail!("Other people can type into this session. No same-host session has matching sharing permissions.");
        }
        Ok(json!({
            "sessions": sessions,
            "remote_status": "source_allows_guest_typing",
        }))
    }

    fn local_peer_rows(
        &self,
        store: &mut super::local_host::authz::store::Store,
        local: Vec<super::local_host::protocol::Launch>,
    ) -> Result<Vec<Value>> {
        if local.is_empty() {
            return Ok(Vec::new());
        }
        let now = super::local_host::authz::store::now_secs();
        let host_id = store.host_id()?;
        let history = super::local_host::history::History::open(&self.local_dir)?;
        let mut rows = Vec::new();
        for launch in local {
            let pinned_locally = store
                .target(&launch.id)?
                .is_none_or(|(pinned, _, _)| pinned == host_id);
            if pinned_locally && store.local_message_allowed(&self.session, &launch.id, now)? {
                let title = history
                    .session_title(&launch.id)?
                    .unwrap_or_else(|| launch.title());
                rows.push(json!({
                    "session_id": launch.id,
                    "title": title,
                    "agent": launch.agent,
                    "owner": "you",
                    "connected": true,
                    "cwd": launch.cwd,
                    "local": true,
                }));
            }
        }
        Ok(rows)
    }

    async fn central_directory(&self) -> Result<Value> {
        let reply = self.central_request(Method::GET, &["peers"], None).await?;
        let sessions = reply["sessions"]
            .as_array()
            .context("invalid server directory")?;
        // Only the local pairing path can attest machine identity. Project the
        // established server fields so a relay cannot impersonate those rows.
        let sessions: Vec<_> = sessions
            .iter()
            .filter_map(Value::as_object)
            .map(|row| {
                let mut row = row.clone();
                row.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "session_id"
                            | "title"
                            | "agent"
                            | "owner_email"
                            | "last_seen_at"
                            | "connected"
                            | "state"
                            | "reachable"
                            | "readable"
                            | "conversation"
                    )
                });
                row
            })
            .collect();
        Ok(json!({
            "project_id": reply["project_id"],
            "owner_email": reply["owner_email"],
            "sessions": sessions,
        }))
    }

    async fn send_signed(&self, body: Option<Value>) -> Result<Value> {
        use super::local_host::agent_link as link;
        let body = body.context("missing message body")?;
        let get = |k: &str| body[k].as_str().map(str::to_owned);
        let target = get("recipient_session_id").context("recipient_session_id is required")?;
        let text = get("text").context("text is required")?;
        let idem = get("idempotency_key").context("idempotency_key is required")?;
        let reply_to = get("reply_to");
        let registered = link::registered_sessions(&self.local_dir).await?;
        anyhow::ensure!(
            registered.iter().any(|status| status.registration.launch.id == self.session),
            "this session is not registered with the local host; messages are signed only for managed sessions"
        );
        let registered_locally = registered.iter().any(|status| {
            let launch = &status.registration.launch;
            launch.id == target
                && launch.id != self.session
                && (launch.agent != conversations_core::AgentKind::Zsh
                    || status
                        .native_session_id
                        .as_deref()
                        .is_some_and(|native| !native.is_empty()))
        });
        let (local, offline_pinned_local) = {
            let mut store = super::local_host::authz::store::Store::open(&self.local_dir)?;
            let host_id = store.host_id()?;
            let known_local_session = if target == self.session {
                false
            } else {
                match store.session(&target)? {
                    Some(session) => {
                        session.agent != conversations_core::AgentKind::Zsh
                            || store.native_for(&target)?.is_some()
                    }
                    None => false,
                }
            };
            let pin = store.target(&target)?;
            let pinned_locally = pin
                .as_ref()
                .is_some_and(|(pinned, _, _)| pinned == &host_id);
            let fresh_send = store.send_get(&self.session, &target, &idem)?.is_none();
            let genuine_local_reply = known_local_session
                && match reply_to.as_deref() {
                    Some(reply) => matches!(
                        store.inbox_origin(&self.session, reply)?,
                        Some((from, Some(from_host))) if from == target && from_host == host_id
                    ),
                    None => false,
                };
            let local = (registered_locally || genuine_local_reply)
                && pin.as_ref().is_none_or(|(pinned, _, _)| pinned == &host_id);
            (
                local,
                !registered_locally && known_local_session && pinned_locally && fresh_send,
            )
        };
        anyhow::ensure!(
            local || !offline_pinned_local,
            "recipient is an offline local session; new messages require it to resume, while a genuine reply may be queued"
        );
        let machine = if local {
            None
        } else {
            self.route_to_paired_machine(&target).await?
        };
        let now = super::local_host::authz::store::now_secs;
        let begin = link::begin_send(
            &self.local_dir,
            &self.session,
            &target,
            &text,
            reply_to.as_deref(),
            &idem,
            now(),
            machine.as_ref(),
            local,
        )?;
        match begin {
            link::Begin::Done(row) => Ok(json!({
                "id": row.message_id, "status": row.state,
                "recipient_session_id": target, "note": state_note(&row.state),
            })),
            link::Begin::Post(prepared) => {
                let (status, detail) = self.exchange(&prepared).await.context(
                    "no signed answer: the message may or may not have been admitted; retry with the same idempotency_key",
                )?;
                match status.as_str() {
                    "executed" | "replayed" => {
                        let state = link::mark_queued(
                            &self.local_dir,
                            &self.session,
                            &target,
                            &idem,
                            &prepared.message_id,
                            now(),
                        )?;
                        Ok(json!({
                            "id": prepared.message_id, "status": state,
                            "recipient_session_id": target, "note": state_note(&state),
                        }))
                    }
                    "refused"
                        if detail.as_deref() == Some("unknown operation") && machine.is_some() =>
                    {
                        bail!("the paired target does not support paired-machine messaging; update its Conversations host")
                    }
                    other => bail!(
                        "the recipient host answered `{other}`{}",
                        detail.map(|d| format!(": {d}")).unwrap_or_default()
                    ),
                }
            }
        }
    }

    /// Resolve private recipients exclusively from host-authenticated directories.
    async fn route_to_paired_machine(
        &self,
        target: &str,
    ) -> Result<Option<super::local_host::authz::store::PairedMachine>> {
        use super::local_host::{authz::store::Store, machines, private_peer};
        let store = Store::open(&self.local_dir)?;
        let paired = store.paired_machines()?;
        let pin = store.target(target)?;
        if let Some((host, _, _)) = &pin {
            anyhow::ensure!(
                !store.machine_unpaired(host)?,
                "the recipient machine has been unpaired"
            );
            if !paired.iter().any(|machine| &machine.host_id == host) {
                return Ok(None);
            }
        }
        if paired.is_empty() {
            return Ok(None);
        }
        store.require_paired_tools(&self.session)?;
        let relay = private_peer::Relay {
            http: &self.http,
            origin: &self.origin,
            cookie: self.cookie.as_deref(),
        };
        let answers = futures::future::join_all(paired.iter().map(|machine| {
            machines::discover_sessions(&relay, &self.local_dir, machine, &self.session)
        }))
        .await;
        let mut matches = paired
            .into_iter()
            .zip(answers)
            .filter_map(|(machine, answer)| {
                answer
                    .ok()?
                    .iter()
                    .any(|row| row["session_id"] == target)
                    .then_some(machine)
            });
        let machine = matches
            .next()
            .context("recipient was not found in a verified paired-machine directory")?;
        anyhow::ensure!(
            matches.next().is_none(),
            "multiple paired machines claim this recipient"
        );
        anyhow::ensure!(
            pin.is_none_or(|(host, _, _)| host == machine.host_id),
            "verified recipient conflicts with the existing session pin"
        );
        let mut store = Store::open(&self.local_dir)?;
        store.remember_session_routes(&self.session, &machine.host_id, std::iter::once(target))?;
        anyhow::ensure!(
            !store.conflicting_session_route(&self.session, target, &machine.host_id)?,
            "another machine previously confirmed this recipient for this source session"
        );
        Ok(Some(machine))
    }

    /// Send one prepared (already signed, already stored) request to its pinned
    /// host on a private channel (central carries only signaling) and return
    /// the host's signed `(status, detail)` for exactly it.
    async fn exchange(
        &self,
        prepared: &super::local_host::agent_link::Prepared,
    ) -> Result<(String, Option<String>)> {
        use super::local_host::{private_peer, settings::Settings};
        if !prepared.is_paired_message()
            && super::local_host::authz::store::Store::open(&self.local_dir)?.host_id()?
                == prepared.host_id
        {
            return prepared.exchange_local(&self.local_dir).await;
        }
        if prepared.is_paired_message() {
            super::local_host::authz::store::Store::open(&self.local_dir)?
                .require_paired_tools(&self.session)?;
            anyhow::ensure!(
                super::local_host::agent_link::source_registered(&self.local_dir, &self.session)
                    .await?,
                "paired messaging requires a registered source session"
            );
        }
        let transport = Settings::load(&self.local_dir)?.transport;
        let relay = private_peer::Relay {
            http: &self.http,
            origin: &self.origin,
            cookie: self.cookie.as_deref(),
        };
        private_peer::exchange(&relay, &self.local_dir, prepared, &transport).await
    }

    /// Re-checked by native delivery immediately before it hands a message to
    /// the agent: the message is still undelivered here and its sender still
    /// holds a current grant (a revoked one is marked `revoked` and withheld).
    pub(crate) fn still_deliverable(&self, message_id: &str) -> Result<bool> {
        use super::local_host::authz::{self, store::now_secs};
        authz::ensure_dir(&self.local_dir)?;
        Ok(authz::store::Store::open(&self.local_dir)?
            .inbox_message(&self.session, message_id, now_secs())?
            .is_some())
    }

    async fn local_inbox(&self, body: Option<Value>) -> Result<Value> {
        use super::local_host::authz::{self, store::now_secs};
        let body = body.unwrap_or_else(|| json!({}));
        let ack: Vec<String> = body["acknowledge"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let wait = body["wait_seconds"].as_u64().unwrap_or(0).min(25);
        authz::ensure_dir(&self.local_dir)?;
        let mut store = authz::store::Store::open(&self.local_dir)?;
        if !ack.is_empty() {
            store.inbox_mark(&self.session, &ack, "acknowledged", now_secs())?;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait);
        loop {
            let rows = store.inbox_deliverable(&self.session, now_secs(), 50)?;
            if !rows.is_empty() || std::time::Instant::now() >= deadline {
                let ids: Vec<String> = rows.iter().map(|r| r.message_id.clone()).collect();
                store.inbox_mark(&self.session, &ids, "received", now_secs())?;
                let messages: Vec<_> = rows.into_iter().map(|r| r.into_agent_message()).collect();
                return Ok(json!({ "messages": messages }));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    /// A received message: this host's inbox record. A sent message: a fresh
    /// signed question to the recipient host pinned for it, whose signed answer
    /// must name exactly that question. Without one, the last state that host
    /// vouched for is reported as stale, with the reason.
    async fn message_status(&self, id: &str) -> Result<Value> {
        use super::local_host::{agent_link as link, authz::store::now_secs};
        match link::lookup(&self.local_dir, &self.session, id, now_secs())? {
            None => bail!("unknown message"),
            Some(link::Lookup::Received { state, source }) => Ok(json!({
                "id": id, "status": state, "direction": "received", "session_id": source,
            })),
            Some(link::Lookup::Sent { row, query }) => {
                let target = row.target.clone();
                let answer = match &query {
                    Some(query) => self.exchange(query).await,
                    None => Err(anyhow::anyhow!(
                        "the recipient is no longer paired with the host this message went to"
                    )),
                };
                let status = link::after_query(&self.local_dir, *row, answer, now_secs())?;
                Ok(json!({
                    "id": id, "status": status.state, "direction": "sent", "session_id": target,
                    "stale": status.unavailable.is_some(), "unavailable": status.unavailable,
                    "checked_at": status.checked_at.map(link::iso),
                    "note": state_note(&status.state),
                }))
            }
        }
    }

    async fn local_handoff(&self, body: Option<Value>) -> Result<Value> {
        let body = body.context("missing handoff body")?;
        let agent = match body["agent"].as_str() {
            None => None,
            Some(name) => Some(
                serde_json::from_value::<conversations_core::AgentKind>(json!(name))
                    .context("unknown agent")?,
            ),
        };
        super::local_host::agent_link::local_handoff(
            &self.local_dir,
            &self.session,
            body["idempotency_key"]
                .as_str()
                .context("idempotency_key is required")?,
            body["brief"].as_str().context("brief is required")?,
            agent,
            body["model"].as_str().map(str::to_owned),
            body["variant"].as_str().map(str::to_owned),
        )
        .await
    }

    /// Ask a paired machine to start a handoff child. The source stays
    /// here; the child's working directory and launcher are validated on the
    /// target. A retry with the same idempotency key reuses the signed bytes
    /// and the recorded child session id, so no second child can be started.
    async fn remote_handoff(&self, body: Option<Value>) -> Result<Value> {
        use super::local_host::{
            agent_link::{self as link, BeginPairedStart},
            authz::store::{now_secs, Store},
            machines, private_peer,
            settings::Settings,
        };
        let body = body.context("missing handoff body")?;
        let get = |k: &str| body[k].as_str().map(str::to_owned);
        let needle = get("machine")
            .context("machine is required: pass a paired machine label or fingerprint")?;
        let brief = get("brief").context("brief is required")?;
        let idem = get("idempotency_key").context("idempotency_key is required")?;
        let agent_name = get("agent").context("agent is required for paired-machine handoffs; sessions_handoff on a paired target cannot infer it yet")?;
        let agent = match serde_json::from_value::<conversations_core::AgentKind>(json!(agent_name))
        {
            Ok(kind) => kind,
            Err(_) => bail!("unknown agent: choose claude, codex, or opencode"),
        };
        anyhow::ensure!(
            matches!(
                agent,
                conversations_core::AgentKind::Claude
                    | conversations_core::AgentKind::Codex
                    | conversations_core::AgentKind::OpenCode
            ),
            "paired-machine handoffs cannot start a bare shell"
        );
        let cwd = get("cwd");
        let model = conversations_core::messaging::validate_handoff_model(
            agent,
            body["model"].as_str(),
            body["variant"].as_str(),
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        anyhow::ensure!(
            link::source_registered(&self.local_dir, &self.session).await?,
            "this session is not registered with the local host; paired-machine starts sign only for managed sessions"
        );
        // The guest-typing rule lives in one function. Called here before
        // signing so a source that lets a guest type cannot steer a start, and
        // again below (see note) when the signed bytes reach the channel.
        tokio::task::spawn_blocking({
            let dir = self.local_dir.clone();
            let source = self.session.clone();
            move || Store::open(&dir)?.require_paired_tools(&source)
        })
        .await??;
        let machine = {
            let dir = self.local_dir.clone();
            tokio::task::spawn_blocking(move || machines::resolve_paired_machine(&dir, &needle))
                .await??
        };
        let model_json = model
            .as_ref()
            .map(|m| serde_json::to_value(m).expect("serialisable"));
        let begin = {
            let dir = self.local_dir.clone();
            let source = self.session.clone();
            let machine = machine.clone();
            let idem = idem.clone();
            let brief = brief.clone();
            let cwd = cwd.clone();
            let model_json = model_json.clone();
            let agent_str = agent.as_str().to_owned();
            tokio::task::spawn_blocking(move || {
                link::begin_paired_start(
                    &dir,
                    &source,
                    &machine,
                    &agent_str,
                    cwd.as_deref(),
                    &brief,
                    None,
                    &idem,
                    model_json.as_ref(),
                    now_secs(),
                )
            })
            .await??
        };
        match begin {
            BeginPairedStart::Done {
                child,
                host_id,
                label,
                state,
            } => Ok(json!({
                "session_id": child,
                "source_session_id": self.session,
                "host_id": host_id,
                "machine": label,
                "status": paired_status(&state),
                "dispatched": true,
                "agent": agent.as_str(),
                "model": body.get("model"),
                "variant": body.get("variant"),
                "note": paired_note(&state),
            })),
            BeginPairedStart::Post {
                prepared,
                lookup,
                child,
                label,
            } => {
                // Guest-typing rule is re-checked immediately before the
                // signed bytes are written to the channel: a guest grant
                // added between `begin_paired_start` and now must not slip
                // through.
                {
                    let dir = self.local_dir.clone();
                    let source = self.session.clone();
                    tokio::task::spawn_blocking(move || {
                        Store::open(&dir)?.require_paired_tools(&source)
                    })
                    .await??;
                }
                let transport = Settings::load(&self.local_dir)?.transport;
                let relay = private_peer::Relay {
                    http: &self.http,
                    origin: &self.origin,
                    cookie: self.cookie.as_deref(),
                };
                let (status, detail) = private_peer::exchange(
                    &relay,
                    &self.local_dir,
                    &prepared,
                    &transport,
                )
                .await
                .map_err(|error| paired_exchange_error(error,
                    "no signed answer: the paired start may or may not have been admitted; retry with the same idempotency_key",
                ))?;
                let host_id = prepared.host_id.clone();
                let status = if lookup && status == "executed" {
                    match detail.as_deref() {
                        Some("started") => "replayed",
                        Some("failed") => "failed",
                        _ => "uncertain",
                    }
                } else {
                    status.as_str()
                };
                match status {
                    "executed" | "replayed" => {
                        let state = match status {
                            "executed" => "started",
                            _ => "replayed",
                        };
                        let dir = self.local_dir.clone();
                        let source = self.session.clone();
                        let idem_c = idem.clone();
                        tokio::task::spawn_blocking(move || {
                            link::mark_paired_started(&dir, &source, &idem_c, state, None)
                        })
                        .await??;
                        Ok(json!({
                            "session_id": child,
                            "source_session_id": self.session,
                            "host_id": host_id,
                            "machine": label,
                            "status": paired_status(state),
                            "dispatched": true,
                            "agent": agent.as_str(),
                            "model": body.get("model"),
                            "variant": body.get("variant"),
                            "note": paired_note(state),
                        }))
                    }
                    "refused" if detail.as_deref() == Some("unknown operation") => {
                        bail!("the paired target does not support paired-machine session start; update its Conversations host")
                    }
                    other => {
                        let reason = detail
                            .as_deref()
                            .map(|d| format!("{other}: {d}"))
                            .unwrap_or_else(|| other.to_owned());
                        let dir = self.local_dir.clone();
                        let source = self.session.clone();
                        let idem_c = idem.clone();
                        let reason_for_store = reason.clone();
                        let state = if other == "failed" {
                            "failed"
                        } else {
                            "uncertain"
                        };
                        tokio::task::spawn_blocking(move || {
                            link::mark_paired_started(
                                &dir,
                                &source,
                                &idem_c,
                                state,
                                Some(&reason_for_store),
                            )
                        })
                        .await??;
                        if state == "uncertain" {
                            bail!("the paired start was not confirmed ({reason}); retry with the same idempotency_key")
                        }
                        bail!("the paired target refused the start ({reason})")
                    }
                }
            }
        }
    }

    async fn local_end(&self, body: Option<Value>) -> Result<Value> {
        use super::local_host::agent_link as link;
        use super::local_host::protocol::{ClientMessage, ServerMessage};
        let body = body.context("missing end body")?;
        let session_id = body["session_id"]
            .as_str()
            .context("session_id is required")?
            .to_owned();
        // If this child was started on a paired machine, route the end through
        // the private channel instead of the local socket. The target
        // re-checks the pairing and the recorded start.
        let dir = self.local_dir.clone();
        let session_for_lookup = session_id.clone();
        let paired = tokio::task::spawn_blocking(move || {
            link::paired_start_by_child(&dir, &session_for_lookup)
        })
        .await??;
        if let Some(row) = paired {
            return self.remote_end(session_id, row).await;
        }
        match super::local_host::request(
            &self.local_dir,
            ClientMessage::EndHandoff {
                source: self.session.clone(),
                session_id: session_id.clone(),
            },
        )
        .await?
        {
            ServerMessage::EndHandoffResult {
                status,
                host_notified,
            } => Ok(json!({"session_id":session_id,"status":status,"host_notified":host_notified})),
            ServerMessage::Error { message } => bail!("{message}"),
            _ => bail!("unexpected local end response"),
        }
    }

    /// End a child that this session started on a paired machine. The
    /// source-side `paired_tools_allowed` check runs here before signing.
    async fn remote_end(
        &self,
        session_id: String,
        row: super::local_host::authz::store::PairedStartSendRow,
    ) -> Result<Value> {
        use super::local_host::{
            agent_link as link,
            authz::store::{now_secs, Store},
            private_peer,
            settings::Settings,
        };
        {
            let dir = self.local_dir.clone();
            let source = self.session.clone();
            tokio::task::spawn_blocking(move || Store::open(&dir)?.require_paired_tools(&source))
                .await??;
        }
        let machine = {
            let dir = self.local_dir.clone();
            let host_id = row.host_id.clone();
            tokio::task::spawn_blocking(move || {
                Store::open(&dir)?
                    .paired_machine(&host_id)?
                    .context("the paired machine is no longer paired")
            })
            .await??
        };
        let prepared = {
            let dir = self.local_dir.clone();
            let source = self.session.clone();
            let child = session_id.clone();
            let machine = machine.clone();
            tokio::task::spawn_blocking(move || {
                link::prepare_paired_end(&dir, &machine, &source, &child, now_secs())
            })
            .await??
        };
        let transport = Settings::load(&self.local_dir)?.transport;
        let relay = private_peer::Relay {
            http: &self.http,
            origin: &self.origin,
            cookie: self.cookie.as_deref(),
        };
        let (status, detail) =
            private_peer::exchange(&relay, &self.local_dir, &prepared, &transport)
                .await
                .map_err(|error| {
                    paired_exchange_error(
                        error,
                        "no signed answer: the paired end may or may not have taken effect; retry",
                    )
                })?;
        match status.as_str() {
            "executed" | "replayed" => Ok(json!({
                "session_id": session_id,
                "status": "ending",
                "host_notified": true,
                "machine": machine.label,
            })),
            "refused" if detail.as_deref() == Some("unknown operation") => bail!(
                "the paired target does not support paired-machine session end; update its Conversations host"
            ),
            other => {
                let reason = detail
                    .as_deref()
                    .map(|d| format!("{other}: {d}"))
                    .unwrap_or_else(|| other.to_owned());
                bail!("the paired target refused the end ({reason})")
            }
        }
    }

    async fn central_request(
        &self,
        method: Method,
        segments: &[&str],
        body: Option<Value>,
    ) -> Result<Value> {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid server origin"))?
            .extend(["api", "agent-messaging", "sessions", &self.session])
            .extend(segments);
        let mut request = self.http.request(method, url);
        if let Some(cookie) = &self.cookie {
            request = request.header(reqwest::header::COOKIE, cookie);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .context("Conversations messaging request failed")?;
        let status = response.status();
        let text = response
            .text()
            .await
            .context("Conversations response could not be read")?;
        let body: Value = match serde_json::from_str(&text) {
            Ok(body) => body,
            Err(_) if matches!(status.as_u16(), 404 | 405) => bail!(
                "Conversations HTTP {}: this server does not support the operation; update the Conversations server",
                status.as_u16()
            ),
            // axum rejects an unknown request field with plain text.
            Err(_) if status.as_u16() == 422 && text.contains("unknown field") => bail!(
                "Conversations HTTP 422: this server does not accept every argument this CLI sent; update the Conversations server, or retry without the newer arguments such as model"
            ),
            Err(_) if !status.is_success() => bail!(
                "Conversations HTTP {}: {}",
                status.as_u16(),
                text.chars().take(300).collect::<String>()
            ),
            Err(error) => {
                return Err(error).context("Conversations returned a non-JSON response")
            }
        };
        if segments == ["peers"] {
            if status.as_u16() == 409 && body["reason"] == "unknown_source_session" {
                return Err(UnknownDirectorySource.into());
            }
            if status.as_u16() == 404 {
                bail!("Peer discovery for session {} failed at {} (HTTP 404). The cause cannot be determined from this response.", self.session, self.origin);
            }
        }
        if !status.is_success() {
            bail!(
                "Conversations HTTP {}: {}",
                status.as_u16(),
                body["error"].as_str().unwrap_or("request rejected")
            );
        }
        Ok(body)
    }
}

fn state_note(state: &str) -> &'static str {
    match state {
        "queued" => "Admitted into the recipient host's local inbox after signature, host and grant checks. Not proof the agent consumed it or completed any work.",
        "received" => "The recipient host reports its agent fetched the message. Not proof of handling.",
        "acknowledged" => "The recipient host reports the message was acknowledged by its agent or answered by a reply. Not proof of completion.",
        "absent" => "The recipient host holds no such message from this machine. Retry messages_send with the same idempotency_key.",
        "unconfirmed" => "The recipient host never confirmed admission. Retry messages_send with the same idempotency_key.",
        _ => "",
    }
}

fn paired_exchange_error(error: anyhow::Error, unknown: &'static str) -> anyhow::Error {
    if error.is::<super::local_host::authz::store::PairedSourceRefused>() {
        error
    } else {
        error.context(unknown)
    }
}

fn paired_status(state: &str) -> &'static str {
    match state {
        "started" | "replayed" => "started",
        other => other_static(other),
    }
}

fn other_static(state: &str) -> &'static str {
    match state {
        "failed" => "failed",
        "uncertain" => "uncertain",
        _ => "started",
    }
}

fn paired_note(state: &str) -> &'static str {
    match state {
        "started" => "The paired target reports the child session has started on that machine. Follow it in that host's UI or use sessions_end with its session id.",
        "replayed" => "The paired target already held this request and replayed its earlier result; no second child was started.",
        "failed" => "The paired target refused the start. See the error in the response for details.",
        "uncertain" => "The paired target did not confirm the start in time. Retry with the same idempotency key.",
        _ => "",
    }
}

fn validated_origin(server: &str) -> Result<Url> {
    let url = Url::parse(server)?;
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("messaging requires an HTTPS server or an HTTP loopback origin");
    }
    Ok(url)
}

pub(crate) fn read_cookie_file(path: &std::path::Path) -> Result<String> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        bail!("cookie file must be a regular file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            bail!("cookie file must be owner-only");
        }
    }
    let cookie = std::fs::read_to_string(path)?.trim().to_owned();
    if !cookie.starts_with("conversations.sid=") || cookie.contains(['\n', '\r', ';']) {
        bail!("cookie file must contain one Conversations session cookie");
    }
    Ok(cookie)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_require_a_safe_origin() {
        for url in [
            "http://other.example",
            "https://user:password@example.com",
            "https://example.com/api",
            "https://example.com?x=1",
            "https://example.com#x",
        ] {
            assert!(validated_origin(url).is_err(), "{url}");
        }
        for url in [
            "https://example.com",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:8080",
        ] {
            assert!(validated_origin(url).is_ok(), "{url}");
        }
    }

    // Run the fixture in a child process so HOME and the stale wrapper path are
    // isolated without changing environment variables in parallel test threads.
    #[test]
    fn managed_client_uses_per_server_runtime() {
        const CHILD: &str = "CONVERSATIONS_MESSAGING_RUNTIME_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "commands::messaging::tests::managed_client_uses_per_server_runtime",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("HOME", home.path())
                .env("XDG_DATA_HOME", home.path().join("data"))
                .env(
                    "CONVERSATIONS_HOST_DIR",
                    home.path().join("missing-wrapper-runtime"),
                )
                .status()
                .unwrap();
            assert!(
                status.success(),
                "isolated messaging fixture failed: {status}"
            );
            return;
        }

        tokio::runtime::Runtime::new().unwrap().block_on(async {
            use crate::commands::host_owner::HostOwner;
            use crate::commands::local_host::authz::store::Store;
            use crate::commands::local_host::protocol::{
                read_message, write_message, ClientMessage, Launch, Registration, ServerMessage,
                SessionStatus,
            };
            use crate::commands::local_host::Backend;
            use conversations_core::AgentKind;

            let runtime = tempfile::tempdir().unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(runtime.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let server = format!("https://{}.example.test", uuid::Uuid::new_v4());
            let source = uuid::Uuid::new_v4().to_string();
            let native = uuid::Uuid::new_v4().to_string();
            let owner = HostOwner::acquire(&server, Some(runtime.path())).unwrap();
            Store::open(runtime.path())
                .unwrap()
                .bind_native(&source, &native)
                .unwrap();
            let listener =
                tokio::net::UnixListener::bind(runtime.path().join("host.sock")).unwrap();
            let fixture_source = source.clone();
            let fixture_native = native.clone();
            let responder = tokio::spawn(async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    assert!(matches!(
                        read_message::<_, ClientMessage>(&mut socket).await.unwrap(),
                        ClientMessage::Status
                    ));
                    write_message(
                        &mut socket,
                        &ServerMessage::Status {
                            backend: Backend::Normal,
                            sessions: vec![SessionStatus {
                                native_session_id: Some(fixture_native.clone()),
                                native_identity_supported: true,
                                readiness: None,
                                registration: Registration {
                                    launch: Launch {
                                        id: fixture_source.clone(),
                                        agent: AgentKind::Codex,
                                        cwd: "/fixture".into(),
                                        command: vec![],
                                    },
                                    workspace: None,
                                    surface: None,
                                    local_terminal: true,
                                    reconnecting: false,
                                    file_receiver: false,
                                    transfer_gate: false,
                                    effect_gate: false,
                                    paired_end_gate: false,
                                    in_place: false,
                                },
                                local_input_bytes: 0,
                                local_input_dropped_chunks: 0,
                            }],
                            in_place_sessions: true,
                        },
                    )
                    .await
                    .unwrap();
                }
            });
            let client = MessagingClient::with_cookie(&server, &source, None).unwrap();
            let metadata = client
                .session_metadata()
                .await
                .expect("registered source must be found via the active per-server host");
            assert_eq!(
                metadata,
                json!({"agent": "codex", "agent_session_id": native})
            );
            // Keep the socket responding after the owner is dropped: selecting
            // its stale record must produce a successful response and fail this test.

            // Another server and a stopped owner must not borrow this host.
            let other = format!("https://{}.example.test", uuid::Uuid::new_v4());
            let error = MessagingClient::with_cookie(&other, &source, None)
                .unwrap()
                .session_metadata()
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains("local Conversations host is not reachable"));
            drop(owner);
            let error = MessagingClient::with_cookie(&server, &source, None)
                .unwrap()
                .session_metadata()
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains("local Conversations host is not reachable"));
            responder.abort();
        });
    }

    async fn rejection(response: String, path: &'static str, body: Value) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await;
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let client = MessagingClient::with_cookie(&origin, "source", None).unwrap();
        client
            .central_request(Method::POST, &[path], Some(body))
            .await
            .unwrap_err()
            .to_string()
    }

    async fn central_response(response: String) -> (String, Result<Value>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let listen_origin = origin.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).await;
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let client = MessagingClient::with_cookie(&origin, "fresh-session", None).unwrap();
        let result = client.central_directory().await;
        (listen_origin, result)
    }

    fn plain_text_422(body: &str) -> String {
        format!("HTTP/1.1 422 Unprocessable Entity\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    // MCP identity must remain usable after a newer host migrates its database.
    #[tokio::test]
    async fn session_identity_survives_a_newer_host_database() {
        use crate::commands::local_host::protocol::{read_message, write_message};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        drop(crate::commands::local_host::authz::store::Store::open(dir.path()).unwrap());
        let db = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
        db.pragma_update(None, "user_version", 999).unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let native = uuid::Uuid::new_v4().to_string();
        let listener = tokio::net::UnixListener::bind(dir.path().join("host.sock")).unwrap();
        let identity = native.clone();
        let source = session.clone();
        let responder = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request: Value = read_message(&mut socket).await.unwrap();
            assert_eq!(request, json!({"type": "status"}));
            write_message(&mut socket, &json!({
                "type": "status", "backend": "normal", "sessions": [{
                    "launch": {"id": source, "agent": "codex", "cwd": "/fixture", "command": []},
                    "workspace": null, "surface": null, "local_terminal": true,
                    "reconnecting": false, "file_receiver": false,
                    "transfer_gate": false, "effect_gate": false,
                    "native_identity_supported": true,
                    "native_session_id": identity
                }]
            })).await.unwrap();
        });
        let client = MessagingClient::with_cookie("http://127.0.0.1:1", &session, None)
            .unwrap()
            .with_local_dir(dir.path().to_owned());
        let metadata = client.session_metadata().await.unwrap();
        assert_eq!(
            metadata,
            json!({"agent": "codex", "agent_session_id": native})
        );
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            999
        );
        responder.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_host_identity_is_rejected_without_a_native_id_fallback() {
        use crate::commands::local_host::protocol::{read_message, write_message};
        for agent in ["claude", "codex", "opencode"] {
            let dir = tempfile::tempdir().unwrap();
            let source = uuid::Uuid::new_v4().to_string();
            let session = source.clone();
            let listener = tokio::net::UnixListener::bind(dir.path().join("host.sock")).unwrap();
            let responder = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let _: Value = read_message(&mut socket).await.unwrap();
                write_message(&mut socket, &json!({
                    "type": "status", "backend": "normal", "sessions": [{
                        "launch": {"id": session, "agent": agent, "cwd": "/fixture", "command": []},
                        "workspace": null, "surface": null, "local_terminal": true,
                        "reconnecting": false, "file_receiver": false,
                        "transfer_gate": false, "effect_gate": false
                    }]
                })).await.unwrap();
            });
            let client = MessagingClient::with_cookie("http://127.0.0.1:1", &source, None)
                .unwrap()
                .with_local_dir(dir.path().to_owned());
            let error = client.native_session_id().await.unwrap_err().to_string();
            assert!(
                error.contains("restart or upgrade the Conversations host"),
                "{agent}: {error}"
            );
            responder.await.unwrap();
        }
    }

    #[tokio::test]
    async fn host_status_error_is_preserved() {
        use crate::commands::local_host::protocol::{read_message, write_message};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("host.sock")).unwrap();
        let responder = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: Value = read_message(&mut socket).await.unwrap();
            write_message(
                &mut socket,
                &json!({"type": "error", "message": "could not read host status: schema 999"}),
            )
            .await
            .unwrap();
        });
        let client = MessagingClient::with_cookie("http://127.0.0.1:1", "source", None)
            .unwrap()
            .with_local_dir(dir.path().to_owned());
        let error = client.session_metadata().await.unwrap_err().to_string();
        assert_eq!(error, "could not read host status: schema 999");
        responder.await.unwrap();
    }

    #[tokio::test]
    async fn an_older_server_without_the_route_says_to_update_it() {
        let error = rejection(
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into(),
            "end",
            json!({"session_id":"child"}),
        )
        .await;
        assert!(error.contains("update the Conversations server"), "{error}");
        assert!(!error.contains("non-JSON"), "{error}");
    }

    #[tokio::test]
    async fn an_older_server_rejecting_model_says_what_to_do() {
        let model = json!({"model":"anthropic/claude-opus-5-5"});
        let error = rejection(
            plain_text_422(
                "Failed to deserialize the JSON body into the target type: unknown field `model`",
            ),
            "handoffs",
            model.clone(),
        )
        .await;
        assert!(error.contains("update the Conversations server"), "{error}");
        assert!(
            error.contains("without the newer arguments such as model"),
            "{error}"
        );
        // Any other plain-text rejection keeps its own reason.
        let error = rejection(
            plain_text_422("Failed to deserialize the JSON body into the target type: agent: unknown variant `zsh2`"),
            "handoffs",
            model,
        )
        .await;
        assert!(error.contains("unknown variant `zsh2`"), "{error}");
        assert!(
            !error.contains("update the Conversations server"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn central_directory_cannot_claim_verified_machine_provenance() {
        let body = json!({
            "project_id": "published-project",
            "owner_email": "peer@example.test",
            "sessions": [{
                "session_id": "published-peer",
                "title": "Published title",
                "agent": "claude",
                "machine": { "label": "Mac", "fingerprint": "forged" },
                "cwd": "/forged",
                "owner": "you"
            }],
            "reachable_machines": [{ "label": "forged" }],
            "unreachable_machines": [{ "label": "forged" }]
        })
        .to_string();
        let (_, result) = central_response(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )).await;
        assert_eq!(
            result.unwrap(),
            json!({
                "project_id": "published-project",
                "owner_email": "peer@example.test",
                "sessions": [{"session_id":"published-peer", "title":"Published title", "agent":"claude"}]
            })
        );
    }

    #[tokio::test]
    async fn ambiguous_peers_404_preserves_uncertainty() {
        let body = r#"{"error":"not found"}"#;
        let (origin, result) = central_response(
            format!(
                "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            ),
        ).await;
        assert_eq!(result.unwrap_err().to_string(), format!("Peer discovery for session fresh-session failed at {origin}/ (HTTP 404). The cause cannot be determined from this response."));
    }
}
