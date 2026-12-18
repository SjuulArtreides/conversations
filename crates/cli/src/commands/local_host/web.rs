//! Owner-only loopback management. Remote directory entries never grant access.
#[path = "web_access.rs"]
mod access;
#[path = "web_attention.rs"]
mod attention;
#[path = "web_communications.rs"]
mod communications;
#[path = "web_devices.rs"]
mod devices;
pub(super) use devices::{decide_device, pending_devices, setup_link};
#[path = "web_linear.rs"]
mod linear;
#[path = "web_local.rs"]
mod local;
#[path = "web_machines.rs"]
mod machine_pairing;
#[path = "web_metadata.rs"]
mod metadata;
#[path = "web_passkeys.rs"]
mod passkeys;
#[path = "web_pr.rs"]
mod pr;
#[path = "web_projects.rs"]
mod projects;
#[cfg(test)]
#[path = "web_ui_tests.rs"]
mod ui_tests;
#[path = "web_transfers.rs"]
mod uploads;
include!(concat!(env!("OUT_DIR"), "/frontend_assets.rs"));
use super::browser_pairing::DirectoryKey;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

use super::protocol::{
    read_message, write_message, ClientMessage, LocalTerminalInput, ServerMessage,
};
use anyhow::{Context, Result};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path as RoutePath, Query, Request, State,
    },
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use futures::{SinkExt, StreamExt};
use ring::rand::SecureRandom;
use serde::Deserialize;
use serde_json::{json, Value};

use super::authz::{
    self,
    envelope::{key_id, Alg},
    store::Store,
};

pub(super) struct WebState {
    host: OnceLock<Weak<super::daemon::Host>>,
    pub(super) cwd: PathBuf,
    pub(super) dir: PathBuf,
    pub(super) server: String,
    /// The one-time bootstrap token awaiting exchange. The local owner rotates
    /// it over the host socket (`open`); a successful unlock consumes it.
    pending_token: Mutex<Option<(String, String)>>,
    /// The one-time token of a link a remote owner asked this host to open
    /// locally. Separate, so opening it never invalidates a link from
    /// `conversations open`; either works until it is used.
    remote_token: Mutex<Option<(String, String)>>,
    /// When a remote request last opened the management page on this machine.
    last_remote_open: Mutex<Option<std::time::Instant>>,
    revoked: tokio::sync::watch::Sender<u64>,
    pub(super) port: u16,
}

fn random_token() -> Result<String> {
    let mut bytes = [0; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("could not generate local management credential"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

// Separate from host authority migrations. The database uses the same private
// directory and file checks as the host identity database.
fn owner_database(dir: &Path) -> Result<rusqlite::Connection> {
    let db = authz::store::open_private(dir, "web-owner.db")?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS browser_owner(
            id INTEGER PRIMARY KEY CHECK(id = 1),
            cookie TEXT NOT NULL,
            setup_complete INTEGER NOT NULL DEFAULT 0
        );",
    )?;
    Ok(db)
}

impl WebState {
    pub(super) fn attach_host(&self, host: &Arc<super::daemon::Host>) {
        assert!(self.host.set(Arc::downgrade(host)).is_ok());
    }

    fn new(dir: &Path, server: &str, port: u16, cwd: &Path) -> Result<Arc<Self>> {
        let db = owner_database(dir)?;
        db.execute(
            "INSERT OR IGNORE INTO browser_owner(id, cookie, setup_complete) VALUES(1, ?1, 0)",
            [random_token()?],
        )?;
        Ok(Arc::new(Self {
            cwd: cwd.to_owned(),
            host: OnceLock::new(),
            dir: dir.to_owned(),
            server: server.trim_end_matches('/').to_owned(),
            pending_token: Mutex::new(None),
            remote_token: Mutex::new(None),
            last_remote_open: Mutex::new(None),
            revoked: tokio::sync::watch::channel(0).0,
            port,
        }))
    }

    /// A fresh one-time owner link. Its token travels only in the URL fragment
    /// handed to the local browser — never to logs, HTTP requests or the
    /// hosted application.
    pub(super) fn rotate_bootstrap_url(&self) -> Result<String> {
        self.bootstrap_url(&self.pending_token, "/", None)
    }

    /// How often a remote request may open the management page here.
    const REMOTE_OPEN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

    /// Open Host access in a browser on this machine for a remote owner who
    /// needs to change something locally. Only the local browser ever sees the
    /// one-time link: `launch` receives it, nothing returns it. Changes no
    /// setting. `Ok(false)` when another open was attempted too recently; a
    /// failed launch counts as an attempt.
    pub(super) fn open_host_access(
        &self,
        cred_id: Option<&str>,
        launch: impl FnOnce(&str) -> Result<()>,
    ) -> Result<bool> {
        let mut last = self
            .last_remote_open
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| at.elapsed() < Self::REMOTE_OPEN_INTERVAL) {
            return Ok(false);
        }
        *last = Some(std::time::Instant::now());
        let url = self.bootstrap_url(&self.remote_token, "/settings", cred_id)?;
        launch(&url)?;
        Ok(true)
    }

    fn bootstrap_url(
        &self,
        slot: &Mutex<Option<(String, String)>>,
        path: &str,
        focus: Option<&str>,
    ) -> Result<String> {
        let token = random_token()?;
        let focus = focus.map(|id| format!("&focus={id}")).unwrap_or_default();
        let url = format!("http://localhost:{}{path}#token={token}{focus}", self.port);
        let mut pending = slot.lock().unwrap_or_else(|e| e.into_inner());
        let cookie = owner_database(&self.dir)?.query_row(
            "SELECT cookie FROM browser_owner WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        *pending = Some((token, cookie));
        Ok(url)
    }

    // Serialize exchange and revocation. A failed write leaves the token usable.
    fn exchange_token(&self, presented: &str) -> Result<Option<String>> {
        let mut local = self.pending_token.lock().unwrap_or_else(|e| e.into_inner());
        let mut remote = self.remote_token.lock().unwrap_or_else(|e| e.into_inner());
        let pending = if local.as_ref().is_some_and(|(token, _)| token == presented) {
            &mut *local
        } else if remote.as_ref().is_some_and(|(token, _)| token == presented) {
            &mut *remote
        } else {
            return Ok(None);
        };
        let Some((_, issued_cookie)) = pending.as_ref() else {
            return Ok(None);
        };
        let mut db = owner_database(&self.dir)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cookie: String =
            tx.query_row("SELECT cookie FROM browser_owner WHERE id = 1", [], |row| {
                row.get(0)
            })?;
        if &cookie != issued_cookie {
            return Ok(None);
        }
        tx.execute(
            "UPDATE browser_owner SET setup_complete = 1 WHERE id = 1",
            [],
        )?;
        tx.commit()?;
        pending.take();
        Ok(Some(cookie))
    }

    pub(super) fn reset_browser_access(&self) -> Result<()> {
        let mut pending = self.pending_token.lock().unwrap_or_else(|e| e.into_inner());
        let mut remote = self.remote_token.lock().unwrap_or_else(|e| e.into_inner());
        owner_database(&self.dir)?.execute(
            "UPDATE browser_owner SET cookie = ?1, setup_complete = 0 WHERE id = 1",
            [random_token()?],
        )?;
        pending.take();
        remote.take();
        self.revoked.send_modify(|generation| *generation += 1);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn for_test(dir: &Path, server: &str, port: u16, owner_cookie: &str) -> Arc<Self> {
        let state = Self::new(dir, server, port, dir).unwrap();
        owner_database(dir)
            .unwrap()
            .execute(
                "UPDATE browser_owner SET cookie = ?1, setup_complete = 1 WHERE id = 1",
                [owner_cookie],
            )
            .unwrap();
        state
    }
}

/// The loopback management server: bound once, then served until the host
/// that owns it stops.
pub(super) struct WebServer {
    listener: tokio::net::TcpListener,
    state: Arc<WebState>,
}

impl WebServer {
    pub(super) async fn bind(dir: &Path, server: &str, port: u16, cwd: &Path) -> Result<Self> {
        anyhow::ensure!(!SPA_ASSETS.is_empty(), "This CLI has no shared frontend. Run npm ci && npm run build in frontend/, then rebuild the CLI.");
        authz::ensure_dir(dir)?;
        Store::open(dir)?;
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .with_context(|| {
                format!("binding local management server on localhost:{port} (is another process already serving it?)")
            })?;
        let port = listener.local_addr()?.port();
        Ok(Self {
            listener,
            state: WebState::new(dir, server, port, cwd)?,
        })
    }

    pub(super) fn state(&self) -> Arc<WebState> {
        self.state.clone()
    }

    pub(super) fn port(&self) -> u16 {
        self.state.port
    }

    pub(super) async fn serve(
        self,
        shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        axum::serve(self.listener, router(self.state))
            .with_graceful_shutdown(shutdown)
            .await?;
        Ok(())
    }
}

/// Open the owner link in the local browser. The credential stays in the URL
/// fragment, out of logs, HTTP URLs and the hosted application.
pub(super) fn open_local_management(bootstrap_url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let opener = "/usr/bin/open";
    #[cfg(not(target_os = "macos"))]
    let opener = "xdg-open";
    let opener = std::env::var_os("CONVERSATIONS_BROWSER").unwrap_or_else(|| opener.into());
    std::process::Command::new(opener)
        .arg(bootstrap_url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("opening local management; set CONVERSATIONS_BROWSER to an installed browser launcher executable, then run `conversations open`")?;
    Ok(())
}

pub(super) fn router(state: Arc<WebState>) -> Router {
    Router::new()
        .route("/api/unlock", post(unlock))
        .route("/api/status", get(status))
        .route("/api/terminal/{id}", get(terminal))
        .route("/api/users", get(users))
        .route("/api/waiting-keys", get(waiting_keys))
        .route("/api/trust", post(trust))
        .route("/api/trust/upgrade", post(upgrade_owner))
        .route(
            "/api/trust/allow-future-vouches",
            post(allow_future_vouches),
        )
        .route("/api/machines", get(machine_pairing::list))
        .route("/api/machines/pair", post(machine_pairing::pair))
        .route(
            "/api/machines/unpair-preview",
            post(machine_pairing::preview),
        )
        .route("/api/machines/unpair", post(machine_pairing::unpair))
        .route(
            "/api/app",
            get(|| async { Json(json!({"version":env!("CARGO_PKG_VERSION")})) }),
        )
        .route("/api/local", get(local::marker))
        .route("/api/local/sessions", get(local::list))
        .route(
            "/api/local/sessions/{id}/migration",
            get(local::migration_export),
        )
        .route("/api/local/startup-folder", get(local::startup_folder))
        .route("/api/local/migration", post(local::migration_import))
        .route("/api/local/sessions/{id}/prs", get(pr::list))
        .route("/api/local/sessions/{id}/prs/sync", post(pr::sync))
        .route("/api/local/sessions/{id}/prs/comment", post(pr::comment))
        .route("/api/local/sessions/{id}/prs/unlink", post(pr::unlink))
        .route(
            "/api/local/sessions/{id}/linear",
            get(linear::list).delete(linear::unlink),
        )
        .route("/api/local/sessions/{id}/history", get(local::history))
        .route("/api/local/sessions/{id}/fragment", get(local::fragment))
        .route("/api/local/sessions/{id}/search", get(local::search))
        .route("/api/local/sessions/{id}/reopen", post(local::reopen))
        .route("/api/local/sessions/{id}/reply", post(local::reply))
        .route("/api/projects", get(projects::list).post(projects::create))
        .route(
            "/api/projects/{id}",
            get(projects::detail)
                .put(projects::update)
                .delete(projects::delete),
        )
        .route(
            "/api/sessions/{id}/project",
            axum::routing::put(projects::assign).get(projects::membership),
        )
        .route("/api/llm/status", get(projects::llm_status))
        .route("/api/local/passkeys", post(passkeys::operate))
        .route("/api/devices/start", post(devices::start))
        .route("/api/devices/pending", get(devices::pending))
        .route("/api/devices/approve", post(devices::approve))
        .route("/api/devices/reject", post(devices::reject))
        .route("/api/local/start", post(local::start))
        .route(
            "/api/local/sessions/{id}/transfer",
            post(uploads::upload).layer(DefaultBodyLimit::max(uploads::MAX_UPLOAD_BODY)),
        )
        .route(
            "/api/local/sessions/{id}/communications",
            get(communications::list),
        )
        .route(
            "/api/local/sessions/{id}/attention",
            post(attention::request),
        )
        .route(
            "/api/local/sessions/{id}/attention-recipients",
            get(attention::recipients),
        )
        .route("/api/local/notifications", get(attention::list))
        .route(
            "/api/local/sessions/{id}/notifications/{notification}/read",
            post(attention::read),
        )
        .route(
            "/api/local/sessions/{id}/notifications/{notification}/resolve",
            post(attention::resolve),
        )
        .route("/api/local/sessions/{id}/rename", post(metadata::rename))
        .route("/api/local/sessions/{id}/publication", get(access::status))
        .route(
            "/api/local/sessions/{id}/publication/share",
            post(access::share),
        )
        .route(
            "/api/local/sessions/{id}/publication/unshare",
            post(access::unshare),
        )
        .route("/api/local/sessions/{id}/grants", get(access::grants))
        .route("/api/local/sessions/{id}/grants/add", post(access::add))
        .route(
            "/api/local/sessions/{id}/grants/remove",
            post(access::remove),
        )
        .route(
            "/api/local/projects/{id}/grants",
            get(access::project_grants),
        )
        .route(
            "/api/local/projects/{id}/grants/add",
            post(access::project_add),
        )
        .route(
            "/api/local/projects/{id}/grants/remove",
            post(access::project_remove),
        )
        .route("/api/local/sessions/{id}/end", post(local::end))
        .route(
            "/api/local/preferences",
            get(local::preferences).put(local::save_preferences),
        )
        .route(
            "/api/local/settings",
            get(local::settings).post(local::save_settings),
        )
        .fallback(spa)
        .layer(DefaultBodyLimit::max(128 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}
fn has_owner_cookie(state: &WebState, headers: &axum::http::HeaderMap) -> bool {
    let expected = owner_database(&state.dir).and_then(|db| {
        Ok(
            db.query_row("SELECT cookie FROM browser_owner WHERE id = 1", [], |row| {
                row.get::<_, String>(0)
            })?,
        )
    });
    let Ok(expected) = expected else {
        return false;
    };
    headers
        .get(header::COOKIE)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|cookies| {
            cookies
                .split(';')
                .any(|part| part.trim().strip_prefix("ac_local_owner=") == Some(expected.as_str()))
        })
}
async fn spa(request: Request) -> Response {
    let path = request.uri().path();
    if path.starts_with("/api/") {
        return error(StatusCode::NOT_FOUND, "Unknown local API.");
    }
    let asset = SPA_ASSETS
        .iter()
        .find(|(name, _)| *name == path)
        .or_else(|| {
            if path
                .rsplit('/')
                .next()
                .is_some_and(|name| !name.contains('.'))
            {
                SPA_ASSETS.iter().find(|(name, _)| *name == "/index.html")
            } else {
                None
            }
        });
    let Some((name, bytes)) = asset else {
        return error(StatusCode::NOT_FOUND, "Frontend asset not found.");
    };
    let mime = if name.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if name.ends_with(".js") {
        "text/javascript"
    } else if name.ends_with(".css") {
        "text/css"
    } else if name.ends_with(".svg") {
        "image/svg+xml"
    } else if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".woff2") {
        "font/woff2"
    } else {
        "application/octet-stream"
    };
    ([(header::CONTENT_TYPE, mime)], *bytes).into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

async fn guard(State(state): State<Arc<WebState>>, request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let hosts = [
        format!("localhost:{}", state.port),
        format!("127.0.0.1:{}", state.port),
    ];
    if !hosts.iter().any(|h| h == host) {
        return error(
            StatusCode::FORBIDDEN,
            "This page is available only on localhost.",
        );
    }
    if (request.method() != Method::GET && request.method() != Method::HEAD)
        || request.uri().path().starts_with("/api/terminal/")
    {
        let origin = request
            .headers()
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok());
        if origin != Some(format!("http://{host}").as_str()) {
            return error(
                StatusCode::FORBIDDEN,
                "Open this action from the local management page.",
            );
        }
    }
    if request.uri().path().starts_with("/api/")
        && request.uri().path() != "/api/unlock"
        && request.uri().path() != "/api/local"
    {
        let authorized = has_owner_cookie(&state, request.headers());
        if !authorized {
            return error(
                StatusCode::UNAUTHORIZED,
                "Open this page using `conversations open` on your laptop.",
            );
        }
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data: blob:; font-src 'self' data:; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"));
    response
}

async fn terminal(
    State(state): State<Arc<WebState>>,
    RoutePath(id): RoutePath<String>,
    headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if uuid::Uuid::parse_str(&id).is_err() {
        return error(StatusCode::BAD_REQUEST, "Invalid session.");
    }
    let mut revoked = state.revoked.subscribe();
    if !has_owner_cookie(&state, &headers) {
        return error(StatusCode::UNAUTHORIZED, "Owner access required.");
    }
    ws.max_message_size(128 * 1024)
        .on_upgrade(move |socket| async move {
            tokio::select! {
                _ = terminal_bridge(socket, state, id) => {},
                _ = revoked.changed() => {},
            }
        })
        .into_response()
}
async fn terminal_bridge(browser: WebSocket, state: Arc<WebState>, id: String) {
    let result: Result<()> = async {
        let mut host = tokio::net::UnixStream::connect(state.dir.join("host.sock")).await?;
        write_message(&mut host, &ClientMessage::LocalTerminal { id }).await?;
        let (mut reader, mut writer) = host.into_split();
        let (mut sender, mut receiver) = browser.split();
        // Separate futures preserve framing reads across the other direction's activity.
        let output = async {
            loop {
                let message: ServerMessage = read_message(&mut reader).await?;
                let failed = matches!(message, ServerMessage::Error { .. });
                sender
                    .send(Message::Text(serde_json::to_string(&message)?.into()))
                    .await?;
                if failed {
                    break;
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        let input = async {
            while let Some(message) = receiver.next().await {
                match message? {
                    Message::Text(text) => {
                        let command: LocalTerminalInput = serde_json::from_str(&text)?;
                        write_message(&mut writer, &command).await?;
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {}
                    _ => anyhow::bail!("unsupported terminal frame"),
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! { result = output => result, result = input => result }
    }
    .await;
    // Dropping the connection closes the browser; it explicitly offers reconnect.
    // Never log terminal input/output or connection errors containing payloads.
    let _ = result;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unlock {
    token: String,
}
async fn unlock(State(state): State<Arc<WebState>>, Json(input): Json<Unlock>) -> Response {
    let owner_cookie = match state.exchange_token(&input.token) {
        Ok(Some(cookie)) => cookie,
        Ok(None) => return error(StatusCode::UNAUTHORIZED, "This local unlock link is invalid or has already been used."),
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "Could not remember browser authorization. Retry after the local storage problem is resolved."),
    };
    let mut response = Json(json!({"ok":true})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "ac_local_owner={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
            owner_cookie
        ))
        .unwrap(),
    );
    response
}

fn local_status(state: &WebState) -> Result<Value> {
    let descriptor = authz::attest::descriptor(&state.dir)?;
    let mut credentials = serde_json::to_value(super::access_metadata::list(&state.dir)?)?;
    // Only a passkey can approve browsers remotely, so the page needs to tell
    // passkeys from raw browser keys.
    let passkeys: std::collections::HashSet<String> = {
        let conn = authz::store::open_private(&state.dir, "authz.db")?;
        let mut stmt = conn.prepare("SELECT cred_id FROM credentials WHERE auth = 'passkey'")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for credential in credentials.as_array_mut().into_iter().flatten() {
        let passkey = credential["kid"]
            .as_str()
            .is_some_and(|kid| passkeys.contains(kid));
        credential["passkey"] = json!(passkey);
    }
    Ok(json!({"descriptor":descriptor,"server":state.server,"credentials":credentials}))
}
async fn status(State(state): State<Arc<WebState>>) -> Response {
    match local_status(&state) {
        Ok(value) => Json(value).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read this host's approved keys.",
        ),
    }
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
}
/// GET `path` (with `query`) on the server with the saved login. Only the
/// parsed public fields leave this process; the saved login never does.
async fn server_get<T: serde::de::DeserializeOwned>(
    server: &str,
    path: &str,
    query: &[(&str, &str)],
) -> Result<T> {
    let cookie = crate::credentials::cookie_for(server).context("not logged in to this server")?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .context("could not prepare the request")?;
    let mut url = reqwest::Url::parse(&format!("{}{path}", server.trim_end_matches('/')))
        .context("invalid server address")?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let mut response = client
        .get(url)
        .header(reqwest::header::COOKIE, cookie)
        .send()
        .await
        .map_err(request_error)?;
    let status = response.status();
    anyhow::ensure!(
        status.is_success(),
        "server answered with status {}",
        status.as_u16()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        anyhow::ensure!(
            chunk.len() <= 256 * 1024 - bytes.len(),
            "directory response too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).context("could not read the answer")
}

fn request_error(err: reqwest::Error) -> anyhow::Error {
    if err.is_timeout() {
        anyhow::anyhow!("timed out after 15 seconds")
    } else {
        anyhow::anyhow!("could not read the answer")
    }
}

async fn users(State(state): State<Arc<WebState>>, Query(search): Query<Search>) -> Response {
    let result: Result<Value> = async {
        anyhow::ensure!(search.q.len() <= 200, "search too long");
        let directory: Directory = server_get(
            &state.server,
            "/api/user-keys",
            &[("q", &search.q), ("limit", "20")],
        )
        .await?;
        Ok(serde_json::to_value(directory)?)
    }
    .await;
    match result { Ok(value) => Json(value).into_response(), Err(_) => error(StatusCode::BAD_GATEWAY,"Could not load published keys. Check your saved server login and that the server supports the key directory.") }
}

#[derive(Deserialize)]
struct Me {
    email: String,
}

/// Browser keys the saved login's own account published that this host has
/// never enrolled. Listing one grants nothing: the owner still
/// compares its fingerprint and approves it here.
async fn waiting_keys(State(state): State<Arc<WebState>>) -> Response {
    match waiting_directory(&state.server, &state.dir, true).await {
        Ok(WaitingDirectory {
            email,
            candidates,
            refused,
            skipped,
            more,
        }) => {
            let keys: Vec<_> = candidates
                .into_iter()
                .map(|candidate| {
                    json!({
                        "kid": candidate.kid,
                        "public_key": candidate.public_key_b64,
                        "alg": "es256",
                        "label": candidate.label,
                        "created_at": candidate.created_at,
                        "previously_refused": refused.contains(&candidate.kid),
                    })
                })
                .collect();
            Json(json!({ "email": email, "keys": keys, "skipped": skipped, "more": more }))
                .into_response()
        }
        Err(reason) => error(
            StatusCode::BAD_GATEWAY,
            &format!("Cannot list browser keys: {reason}."),
        ),
    }
}
pub(super) struct WaitingDirectory {
    email: String,
    pub candidates: Vec<super::browser_pairing::Candidate>,
    refused: std::collections::HashSet<String>,
    pub skipped: usize,
    pub more: usize,
}

#[derive(Deserialize)]
struct WaitingResponse {
    users: Vec<Value>,
}

pub(super) async fn waiting_directory(
    server: &str,
    dir: &Path,
    include_refused: bool,
) -> Result<WaitingDirectory> {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let me: Me = server_get(server, "/api/me", &[]).await?;
        let directory: WaitingResponse = server_get(
            server,
            "/api/user-keys",
            &[("q", &me.email), ("limit", "20")],
        )
        .await?;
        let dir = dir.to_owned();
        tokio::task::spawn_blocking(move || {
            let credentials =
                super::access_metadata::list(&dir).context("could not read local credentials")?;
            let refused = Store::open(&dir)
                .and_then(|s| s.refused_browser_keys())
                .context("could not read local browser refusals")?
                .into_iter()
                .map(|r| r.kid)
                .collect();
            Ok(select_waiting(
                directory,
                me.email,
                &credentials,
                refused,
                include_refused,
            ))
        })
        .await
        .context("could not read local approvals")?
    })
    .await
    .context("timed out after 10 seconds")?
}

fn select_waiting(
    directory: WaitingResponse,
    email: String,
    credentials: &[conversations_core::private_channel::AccessCredential],
    refused: std::collections::HashSet<String>,
    include_refused: bool,
) -> WaitingDirectory {
    let mut entries = Vec::new();
    let mut skipped = 0;
    for user in directory.users {
        let Some(owner) = user["email"].as_str() else {
            skipped += 1;
            continue;
        };
        if owner != email {
            continue;
        }
        let Some(keys) = user["keys"].as_array() else {
            skipped += 1;
            continue;
        };
        for key in keys {
            match serde_json::from_value::<DirectoryKey>(key.clone()) {
                Ok(entry) => entries.push(entry),
                Err(_) => skipped += 1,
            }
        }
    }
    let mut candidates =
        super::browser_pairing::candidates(&entries, credentials, &[], &mut skipped);
    if !include_refused {
        candidates.retain(|c| !refused.contains(&c.kid));
    }
    let more = candidates.len().saturating_sub(20);
    candidates.truncate(20);
    WaitingDirectory {
        email,
        candidates,
        refused,
        skipped,
        more,
    }
}

#[derive(Deserialize, serde::Serialize)]
struct Directory {
    users: Vec<DirectoryUser>,
}
#[derive(Deserialize, serde::Serialize)]
struct DirectoryUser {
    email: String,
    display_name: Option<String>,
    keys: Vec<DirectoryKey>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Trust {
    kid: String,
    public_key: String,
    label: String,
    compared: bool,
    grants: Vec<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    alg: Option<String>,
}
async fn trust(State(state): State<Arc<WebState>>, Json(input): Json<Trust>) -> Response {
    let (alg, alg_str) = match input.alg.as_deref() {
        None | Some("es256") => (Alg::Es256, "es256"),
        Some("ed25519") => (Alg::Ed25519, "ed25519"),
        Some(_) => return error(StatusCode::BAD_REQUEST, "Unsupported key algorithm."),
    };
    let public = match STANDARD.decode(&input.public_key) {
        Ok(public) => public,
        Err(_) => return error(StatusCode::BAD_REQUEST, "Invalid public key."),
    };
    if !input.compared || !alg.valid_public_key(&public) || key_id(&public) != input.kid {
        return error(
            StatusCode::BAD_REQUEST,
            "Compare this exact key's fingerprint with its owner before trusting it.",
        );
    }
    let kind = match input.kind.as_deref() {
        None | Some("owner") => "owner",
        Some("agent") => "agent",
        Some(_) => return error(StatusCode::BAD_REQUEST, "Unsupported credential kind."),
    };
    if alg == Alg::Ed25519 && kind != "agent" {
        return error(
            StatusCode::BAD_REQUEST,
            "Machine agent keys may only be trusted as colleague agent credentials.",
        );
    }
    if kind == "owner" {
        if input.grants.is_empty()
            || input
                .grants
                .iter()
                .any(|g| !is_enrollable_owner_cap(g.as_str()))
        {
            return error(
                StatusCode::BAD_REQUEST,
                "Choose at least one supported permission.",
            );
        }
    } else {
        if !(1..=4).contains(&input.grants.len()) {
            return error(StatusCode::BAD_REQUEST, "Choose 1–4 scoped permissions.");
        }
        let parsed: Result<Vec<authz::store::Grant>, _> = input
            .grants
            .iter()
            .map(|g| authz::store::Grant::parse(g))
            .collect();
        let Ok(grants) = parsed else {
            return error(
                StatusCode::BAD_REQUEST,
                "Colleague keys need explicit session, project, or ceiling permissions.",
            );
        };
        if alg == Alg::Ed25519 {
            if grants.iter().any(|g| {
                g.cap != authz::envelope::Cap::HistoryRead
                    || g.ceiling_only
                    || g.session
                        .as_deref()
                        .and_then(authz::envelope::parse_project_grant_scope)
                        .is_none()
            }) {
                return error(
                    StatusCode::BAD_REQUEST,
                    "Colleague machine agent keys may only hold project-scoped read-only history.read permissions.",
                );
            }
        } else if grants.iter().any(|g| {
            !matches!(
                g.cap,
                authz::envelope::Cap::HistoryRead | authz::envelope::Cap::SessionWrite
            ) || (!g.ceiling_only && g.session.is_none())
        }) {
            return error(
                StatusCode::BAD_REQUEST,
                "Colleague browser keys may only hold scoped history.read or session.write permissions.",
            );
        }
    }
    match authz::enroll_from_cli(&state.dir, kind, alg_str, &input.public_key, &input.label, &input.grants) {
        Ok((kid,_)) => {
            Json(json!({"kid":kid})).into_response()
        }
        Err(e) if e.to_string().contains("already enrolled") => error(StatusCode::CONFLICT,"This key is already enrolled. Its existing permissions were not changed."),
        Err(_) => error(StatusCode::BAD_REQUEST,"Could not trust this key. Use a label of 1–64 printable characters and valid permissions."),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowFutureVouches {
    kid: String,
}

async fn allow_future_vouches(
    State(state): State<Arc<WebState>>,
    Json(input): Json<AllowFutureVouches>,
) -> Response {
    if !authz::envelope::valid_key_id(&input.kid) {
        return error(StatusCode::BAD_REQUEST, "Invalid browser key fingerprint.");
    }
    match Store::open(&state.dir).and_then(|mut store| store.allow_future_vouches(&input.kid)) {
        Ok(cleared) => Json(json!({ "cleared": cleared })).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not clear the browser key refusal.",
        ),
    }
}

/// Owner-held capabilities the local management UI may enroll or add to an
/// existing owner credential. `session.write`, `history.read` and the two
/// session-creating caps have always been accepted. The five owner-only caps
/// below belong to owner keys by design (`Cap::owner_only`) and are what the
/// browser's delegation needs for the PR rail, host settings and sharing to
/// work. A credential enrolled before this list grew can be upgraded via
/// `/api/trust/upgrade` without re-enrolling the passkey.
///
/// `session.pr_sync` is intentionally absent: PR refresh now follows
/// `session.write`, so new enrollments no longer hand out a standalone
/// refresh cap. Existing stored `session.pr_sync` rows remain parseable
/// for wire/storage compatibility and still gate PR commenting flows
/// that build on them, but we do not mint new ones here.
pub(super) fn is_enrollable_owner_cap(cap: &str) -> bool {
    matches!(
        cap,
        "history.read"
            | "session.write"
            | "session.start"
            | "session.reopen"
            | "session.pr_comment"
            | "session.manage_sharing"
            | "host.settings_read"
            | "host.settings_write"
            | "passkey.manage"
            | "browser_trust.manage"
    )
}

/// Owner-only caps that this upgrade path may add to an existing credential.
/// The four caps the trust UI has always accepted are intentionally NOT in
/// this list: narrowing them would never be useful, and only additions are
/// allowed here. `session.pr_sync` is absent for the same reason as in
/// [`is_enrollable_owner_cap`]: the cap is obsolete.
pub(super) fn is_owner_only_upgrade_cap(cap: &str) -> bool {
    matches!(
        cap,
        "session.pr_comment"
            | "session.manage_sharing"
            | "host.settings_read"
            | "host.settings_write"
            | "passkey.manage"
            | "browser_trust.manage"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upgrade {
    kid: String,
    grants: Vec<String>,
}

/// Add owner-only capabilities (host.settings_*, session.pr_sync, …) to an
/// existing owner credential on this laptop. The guard middleware already
/// pins Origin and Host to the loopback management page and requires the
/// one-use owner cookie: this handler is the only way, from this page, to
/// ever broaden what an already-approved key may do, and only within the
/// explicit opt-in list above.
async fn upgrade_owner(State(state): State<Arc<WebState>>, Json(input): Json<Upgrade>) -> Response {
    if input.grants.is_empty()
        || input
            .grants
            .iter()
            .any(|g| !is_owner_only_upgrade_cap(g.as_str()))
    {
        return error(
            StatusCode::BAD_REQUEST,
            "Choose at least one owner-only permission to add.",
        );
    }
    let caps: Vec<authz::envelope::Cap> = input
        .grants
        .iter()
        .filter_map(|g| authz::envelope::Cap::parse(g))
        .collect();
    let mut store = match Store::open(&state.dir) {
        Ok(store) => store,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not open this host's approvals.",
            );
        }
    };
    match store.grant_owner_only_caps(&input.kid, &caps) {
        Ok(added) => {
            let added: Vec<&'static str> = added
                .into_iter()
                .map(authz::envelope::Cap::as_str)
                .collect();
            Json(json!({"kid": input.kid, "added": added})).into_response()
        }
        Err(e) if e.to_string().contains("no credential") => error(
            StatusCode::NOT_FOUND,
            "No approved key on this host has that id.",
        ),
        Err(e) if e.to_string().contains("owner credential") => error(
            StatusCode::CONFLICT,
            "These permissions belong to owner keys only.",
        ),
        Err(e) if e.to_string().contains("revoked") => error(
            StatusCode::CONFLICT,
            "This key is revoked; enroll a new one.",
        ),
        Err(_) => error(
            StatusCode::BAD_REQUEST,
            "Could not add these permissions. Review the owner-only permission list.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ring::signature::KeyPair;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        state: Arc<WebState>,
        token: String,
        base: String,
        task: tokio::task::JoinHandle<()>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
    fn token_of(url: &str) -> String {
        url.rsplit("#token=")
            .next()
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_remote_open_keeps_the_local_link_valid_and_counts_failed_launches() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        super::super::authz::host_id(dir.path()).unwrap();
        let state = WebState::new(dir.path(), "https://example.com", 1, dir.path()).unwrap();
        let local = token_of(&state.rotate_bootstrap_url().unwrap());
        // A launch that fails still counts as an attempt: the next one waits.
        assert!(state
            .open_host_access(None, |_| anyhow::bail!("no browser"))
            .is_err());
        assert!(!state.open_host_access(None, |_| Ok(())).unwrap());
        // After the interval a launch succeeds; its link and the local one both work.
        *state.last_remote_open.lock().unwrap() = None;
        let mut remote = String::new();
        assert!(state
            .open_host_access(Some("abc"), |url| {
                remote = token_of(url);
                Ok(())
            })
            .unwrap());
        assert!(state.exchange_token(&remote).unwrap().is_some());
        assert!(state.exchange_token(&local).unwrap().is_some());
        assert!(state.exchange_token(&remote).unwrap().is_none());
    }

    #[test]
    fn a_remote_open_can_focus_any_credential_not_only_a_passkey() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        // A coding-agent key: no passkey, no remote-approval permissions.
        let (cred_id, _) = super::super::authz::enroll_from_cli(
            dir.path(),
            "agent",
            "ed25519",
            &STANDARD.encode(pair.public_key().as_ref()),
            "bob@example.test: Chrome",
            &["history.read:11111111-1111-4111-8111-111111111111".into()],
        )
        .unwrap();
        let state = WebState::new(dir.path(), "https://example.com", 7, dir.path()).unwrap();
        let mut opened = String::new();
        assert!(state
            .open_host_access(Some(&cred_id), |url| {
                opened = url.to_owned();
                Ok(())
            })
            .unwrap());
        assert!(
            opened.starts_with("http://localhost:7/settings#token="),
            "{opened}"
        );
        assert!(opened.ends_with(&format!("&focus={cred_id}")), "{opened}");
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        super::super::authz::host_id(dir.path()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = WebState::new(dir.path(), "https://example.com", port, dir.path()).unwrap();
        let bootstrap = state.rotate_bootstrap_url().unwrap();
        let token = bootstrap.rsplit("#token=").next().unwrap().to_owned();
        let app = router(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Fixture {
            _dir: dir,
            state,
            token,
            base: format!("http://127.0.0.1:{port}"),
            task,
        }
    }
    async fn cookie(f: &Fixture) -> String {
        let r = reqwest::Client::new()
            .post(format!("{}/api/unlock", f.base))
            .header("Origin", &f.base)
            .json(&json!({"token":f.token}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let cookie = r.headers().get("set-cookie").unwrap().to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Max-Age=31536000"));
        cookie.split(';').next().unwrap().to_owned()
    }
    #[tokio::test]
    async fn a_local_owner_can_allow_a_fresh_vouch_without_restoring_old_grants() {
        use authz::store::{Grant, Kind};
        use authz::vouch::{build_statement, Applied, Reject, VouchOp, VOUCHED_CAPS};
        use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

        let f = fixture().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut mac = Store::open(dir.path()).unwrap();
        let mac_id = mac.host_id().unwrap();
        let mut linux = Store::open(&f.state.dir).unwrap();
        let linux_id = linux.host_id().unwrap();
        let now = authz::store::now_secs();
        linux
            .pair_machine(
                &mac.host_public_key().unwrap(),
                &mac.agent_key().unwrap().1,
                "Mac",
                now,
            )
            .unwrap();
        let pairing = linux.paired_machine(&mac_id).unwrap().unwrap();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = key.public_key().as_ref();
        let mut grants: Vec<Grant> = VOUCHED_CAPS
            .iter()
            .map(|cap| Grant::parse(cap.as_str()).unwrap())
            .collect();
        grants.push(Grant::parse("host.settings_read").unwrap());
        let kid = linux
            .enroll(Kind::Owner, Alg::Es256, public, "Phone", &grants)
            .unwrap();
        let apply = |linux: &mut Store, seq| {
            let (_, payload, signature) = build_statement(
                mac.connection(),
                &linux_id,
                VouchOp::Grant,
                &kid,
                public,
                "es256",
                "Phone",
                seq,
                now,
            )
            .unwrap();
            linux
                .apply_vouch(&payload, &signature, &pairing, now)
                .unwrap()
        };
        assert!(matches!(apply(&mut linux, 1), Ok(Applied::Enrolled { .. })));
        let phone_status = || {
            local_status(&f.state).unwrap()["credentials"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["kid"] == kid)
                .unwrap()
                .clone()
        };
        assert_eq!(phone_status()["vouched_by"][0]["label"], "Mac");
        assert!(!linux.browser_key_waiting(&kid).unwrap());
        linux.revoke_credential(&kid, now).unwrap();
        assert!(matches!(apply(&mut linux, 2), Err(Reject::Refused)));
        assert_eq!(phone_status()["vouch_refused"], true);

        let client = reqwest::Client::new();
        let endpoint = format!("{}/api/trust/allow-future-vouches", f.base);
        let c = cookie(&f).await;
        let request = |origin: &str| {
            client
                .post(&endpoint)
                .header("Origin", origin)
                .json(&json!({"kid":kid}))
        };
        assert_eq!(
            request(&f.base).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request("https://example.com")
                .header("Cookie", &c)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let cleared = request(&f.base).header("Cookie", c).send().await.unwrap();
        assert_eq!(cleared.status(), StatusCode::OK);
        assert_eq!(cleared.json::<Value>().await.unwrap()["cleared"], true);
        let after_clear = phone_status();
        assert_eq!(after_clear["revoked"], true);
        assert!(after_clear.get("vouch_refused").is_none());
        assert!(matches!(apply(&mut linux, 2), Err(Reject::StaleSequence)));
        assert!(matches!(apply(&mut linux, 3), Ok(Applied::Enrolled { .. })));
        let restored = phone_status();
        assert_eq!(restored["revoked"], false);
        assert_eq!(restored["grants"].as_array().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn browser_authorization_survives_host_restart() {
        let f = fixture().await;
        let c = cookie(&f).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let restarted =
            WebState::new(f._dir.path(), "https://example.com", port, f._dir.path()).unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let unrelated =
            WebState::new(other.path(), "https://example.com", port, other.path()).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(&c).unwrap());
        assert!(!has_owner_cookie(&unrelated, &headers));
        let task = tokio::spawn(async move {
            axum::serve(listener, router(restarted)).await.unwrap();
        });
        let client = reqwest::Client::new();
        let response = client
            .get(format!("http://127.0.0.1:{port}/api/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = client
            .post(format!("http://127.0.0.1:{port}/api/unlock"))
            .header("Origin", format!("http://127.0.0.1:{port}"))
            .json(&json!({"token": f.token}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = client
            .get(format!("http://127.0.0.1:{port}/api/status"))
            .header("Cookie", c)
            .send()
            .await
            .unwrap();
        task.abort();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_failed_setup_write_leaves_the_owner_link_usable() {
        let f = fixture().await;
        let db = owner_database(f._dir.path()).unwrap();
        db.execute_batch("CREATE TRIGGER reject_setup BEFORE UPDATE ON browser_owner BEGIN SELECT RAISE(FAIL, 'temporary write failure'); END;").unwrap();
        let client = reqwest::Client::new();
        let attempt = || {
            client
                .post(format!("{}/api/unlock", f.base))
                .header("Origin", &f.base)
                .json(&json!({"token": f.token}))
        };
        assert_eq!(attempt().send().await.unwrap().status(), 500);
        db.execute_batch("DROP TRIGGER reject_setup").unwrap();
        assert_eq!(attempt().send().await.unwrap().status(), 200);
        assert_eq!(attempt().send().await.unwrap().status(), 401);
    }

    #[tokio::test]
    async fn reset_revokes_browser_access_pending_links_and_open_terminals() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let f = fixture().await;
        let old_cookie = cookie(&f).await;
        let other_state = WebState::new(
            f._dir.path(),
            "https://example.com",
            f.state.port,
            f._dir.path(),
        )
        .unwrap();
        let other_link = other_state.rotate_bootstrap_url().unwrap();
        let stale = f.state.rotate_bootstrap_url().unwrap();
        let stale = stale.rsplit("#token=").next().unwrap().to_owned();
        let listener = tokio::net::UnixListener::bind(f.state.dir.join("host.sock")).unwrap();
        let (ready, connected) = tokio::sync::oneshot::channel();
        let host = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _: ClientMessage = read_message(&mut socket).await.unwrap();
            ready.send(()).unwrap();
            assert!(read_message::<_, LocalTerminalInput>(&mut socket)
                .await
                .is_err());
        });
        let mut request = format!(
            "{}/api/terminal/00000000-0000-0000-0000-000000000001",
            f.base.replace("http:", "ws:")
        )
        .into_client_request()
        .unwrap();
        request
            .headers_mut()
            .insert("Origin", f.base.parse().unwrap());
        request
            .headers_mut()
            .insert("Cookie", old_cookie.parse().unwrap());
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        connected.await.unwrap();
        f.state.reset_browser_access().unwrap();
        assert!(other_state
            .exchange_token(other_link.rsplit("#token=").next().unwrap())
            .unwrap()
            .is_none());
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap();
        assert!(matches!(
            closed,
            None | Some(Err(_)) | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_)))
        ));
        host.await.unwrap();
        let client = reqwest::Client::new();
        let response = client
            .get(format!("{}/api/status", f.base))
            .header("Cookie", &old_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        let response = client
            .post(format!("{}/api/unlock", f.base))
            .header("Origin", &f.base)
            .json(&json!({"token": stale}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        let fresh = f.state.rotate_bootstrap_url().unwrap();
        let response = client
            .post(format!("{}/api/unlock", f.base))
            .header("Origin", &f.base)
            .json(&json!({"token": fresh.rsplit("#token=").next().unwrap()}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let fresh_cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert_eq!(
            client
                .get(format!("{}/api/status", f.base))
                .header("Cookie", fresh_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            client
                .get(format!("{}/api/status", f.base))
                .header("Cookie", &old_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }

    #[tokio::test]
    async fn local_management_requires_owner_cookie_host_and_origin() {
        let f = fixture().await;
        let client = reqwest::Client::new();
        let r = client
            .get(format!("{}/api/status", f.base))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        let r = client
            .post(format!("{}/api/unlock", f.base))
            .header("Origin", "https://evil.example")
            .json(&json!({"token":f.token}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let r = client
            .post(format!("{}/api/unlock", f.base))
            .header("Origin", &f.base)
            .json(&json!({"token":"wrong"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        let c = cookie(&f).await;
        let r = client
            .get(format!("{}/api/status", f.base))
            .header("Cookie", &c)
            .header("Host", "evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
        let r = client
            .get(format!("{}/api/status", f.base))
            .header("Cookie", &c)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.json::<Value>().await.unwrap()["descriptor"]
            .as_str()
            .unwrap()
            .starts_with("chd1."));
        let r = client
            .post(format!("{}/api/trust", f.base))
            .header("Cookie", &c)
            .header("Origin", "https://evil.example")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403);
    }
    #[tokio::test]
    async fn a_bootstrap_token_is_single_use_and_the_owner_can_issue_a_fresh_one() {
        let f = fixture().await;
        let client = reqwest::Client::new();
        let unlock = |token: &str| {
            client
                .post(format!("{}/api/unlock", f.base))
                .header("Origin", &f.base)
                .json(&json!({"token":token}))
        };
        // Never issued.
        assert_eq!(unlock("not-issued").send().await.unwrap().status(), 401);
        let first = cookie(&f).await;
        // Already used.
        assert_eq!(unlock(&f.token).send().await.unwrap().status(), 401);
        // The local owner rotates the link over the host socket (`open`)
        // and the fresh token works while the old cookie stays valid.
        let bootstrap = f.state.rotate_bootstrap_url().unwrap();
        let token = bootstrap.rsplit("#token=").next().unwrap().to_owned();
        assert_eq!(unlock(&token).send().await.unwrap().status(), 200);
        let r = client
            .get(format!("{}/api/status", f.base))
            .header("Cookie", &first)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }
    #[tokio::test]
    async fn trust_pins_exact_compared_key_and_never_broadens_existing_grants() {
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let client = reqwest::Client::new();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .unwrap();
        let key = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let kid = super::super::authz::envelope::key_id(key.public_key().as_ref());
        let mut body = json!({"kid":kid,"public_key":STANDARD.encode(key.public_key().as_ref()),"label":"Alex · browser","compared":false,"grants":["history.read"]});
        let send = |v: Value| {
            client
                .post(format!("{}/api/trust", f.base))
                .header("Origin", &f.base)
                .header("Cookie", &cookie)
                .json(&v)
                .send()
        };
        assert_eq!(send(body.clone()).await.unwrap().status(), 400);
        body["compared"] = json!(true);
        body["kid"] = json!("different-key");
        assert_eq!(send(body.clone()).await.unwrap().status(), 400);
        body["kid"] = json!(kid);
        assert_eq!(send(body.clone()).await.unwrap().status(), 200);
        body["grants"] = json!(["history.read", "session.write"]);
        assert_eq!(send(body).await.unwrap().status(), 409);
        let store = super::super::authz::store::Store::open(&f.state.dir).unwrap();
        let caps: Vec<String> = store
            .connection()
            .prepare("SELECT cap FROM grants WHERE cred_id=?1")
            .unwrap()
            .query_map([kid], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(caps, vec!["history.read"]);
    }
    #[tokio::test]
    async fn trust_accepts_scoped_agent_browser_key_and_refuses_host_wide_or_privileged_grants() {
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let client = reqwest::Client::new();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .unwrap();
        let key = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let kid = super::super::authz::envelope::key_id(key.public_key().as_ref());
        const S1: &str = "33333333-3333-4333-8333-333333333333";
        let send = |grants: Value, kind: &str| {
            client
                .post(format!("{}/api/trust", f.base))
                .header("Origin", &f.base)
                .header("Cookie", &cookie)
                .json(&json!({
                    "kid": kid,
                    "public_key": STANDARD.encode(key.public_key().as_ref()),
                    "label": "sjuul@arrakis.tech",
                    "compared": true,
                    "kind": kind,
                    "grants": grants,
                }))
                .send()
        };
        // Unsupported kind, host-wide grants, and privileged capabilities are refused.
        assert_eq!(
            send(json!([format!("history.read:{S1}")]), "admin")
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(
            send(json!(["history.read"]), "agent")
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(
            send(json!([format!("session.start:{S1}")]), "agent")
                .await
                .unwrap()
                .status(),
            400
        );
        assert_eq!(
            send(json!([format!("session.manage_sharing:{S1}")]), "agent")
                .await
                .unwrap()
                .status(),
            400
        );
        // Valid scoped colleague key with read grant + read/write ceiling succeeds once, then 409.
        let valid = json!([
            format!("history.read:{S1}"),
            "ceiling:history.read",
            "ceiling:session.write",
        ]);
        assert_eq!(send(valid.clone(), "agent").await.unwrap().status(), 200);
        assert_eq!(send(valid, "agent").await.unwrap().status(), 409);
        let store = super::super::authz::store::Store::open(&f.state.dir).unwrap();
        let (kind, ceiling): (String, String) = store
            .connection()
            .query_row(
                "SELECT kind, ceiling FROM credentials WHERE cred_id = ?1",
                [&kid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, "agent");
        assert_eq!(ceiling, "history.read,session.write");
        let grants: Vec<(String, String)> = store
            .connection()
            .prepare("SELECT session_id, cap FROM grants WHERE cred_id = ?1")
            .unwrap()
            .query_map([&kid], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(grants, vec![(S1.to_owned(), "history.read".to_owned())]);
    }
    /// A new owner enrolment via the local trust UI must be able to pick the
    /// owner-only capabilities the browser's delegation asks for (PR refresh,
    /// PR comment, sharing management, host settings). Regression for owners
    /// who followed the first-time-setup instructions and ended up with only
    /// `history.read,session.write,session.start,session.reopen` — PR refresh
    /// then fails on the delegation path with "operation outside the
    /// delegation's scope" because the parent credential never held pr_sync.
    #[tokio::test]
    async fn trust_accepts_owner_only_caps_for_new_owner_credential() {
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let client = reqwest::Client::new();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .unwrap();
        let key = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let kid = super::super::authz::envelope::key_id(key.public_key().as_ref());
        let body = json!({
            "kid": kid,
            "public_key": STANDARD.encode(key.public_key().as_ref()),
            "label": "Owner · laptop",
            "compared": true,
            "grants": [
                "history.read",
                "session.write",
                "session.start",
                "session.reopen",
                "session.pr_comment",
                "session.manage_sharing",
                "host.settings_read",
                "host.settings_write",
                "passkey.manage",
            ],
        });
        let response = client
            .post(format!("{}/api/trust", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let store = super::super::authz::store::Store::open(&f.state.dir).unwrap();
        let mut caps: Vec<String> = store
            .connection()
            .prepare("SELECT cap FROM grants WHERE cred_id=?1 ORDER BY cap")
            .unwrap()
            .query_map([&kid], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        caps.sort();
        // PR refresh now follows session.write, so there is no standalone
        // session.pr_sync cap on a freshly enrolled owner.
        assert_eq!(
            caps,
            vec![
                "history.read",
                "host.settings_read",
                "host.settings_write",
                "passkey.manage",
                "session.manage_sharing",
                "session.pr_comment",
                "session.reopen",
                "session.start",
                "session.write",
            ]
        );
    }

    /// The trust endpoint refuses to mint the obsolete `session.pr_sync`
    /// cap: new credentials rely on `session.write` for PR refresh.
    #[tokio::test]
    async fn trust_refuses_to_mint_obsolete_pr_sync_cap() {
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let client = reqwest::Client::new();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .unwrap();
        let key = ring::signature::EcdsaKeyPair::from_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8.as_ref(),
            &rng,
        )
        .unwrap();
        let kid = super::super::authz::envelope::key_id(key.public_key().as_ref());
        let body = json!({
            "kid": kid,
            "public_key": STANDARD.encode(key.public_key().as_ref()),
            "label": "Owner · laptop",
            "compared": true,
            "grants": [
                "history.read",
                "session.write",
                "session.pr_sync",
            ],
        });
        let response = client
            .post(format!("{}/api/trust", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
    }

    /// The legacy-owner repair path. A credential enrolled before the trust
    /// allowlist grew holds only the historical four caps; adding
    /// `session.pr_comment` (etc.) through this endpoint must (a) require
    /// the owner cookie, (b) only accept owner-only caps, (c) land the
    /// cap in both `grants` (host-wide) and the credential's `ceiling` so a
    /// fresh browser delegation includes it. Agent credentials are refused.
    ///
    /// `session.pr_sync` is no longer an upgradable cap: PR refresh now
    /// follows `session.write`, which the legacy four-cap owner already
    /// holds. The test proves the upgrade endpoint refuses the obsolete
    /// name.
    #[tokio::test]
    async fn upgrade_adds_owner_only_caps_only_to_owner_credential_and_requires_cookie() {
        use super::super::authz;
        let f = fixture().await;
        let client = reqwest::Client::new();
        // A legacy owner with exactly the four caps the LIVE EVIDENCE shows.
        let rng = ring::rand::SystemRandom::new();
        let owner_pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let owner_pair = ring::signature::Ed25519KeyPair::from_pkcs8(owner_pkcs8.as_ref()).unwrap();
        let owner_pub = owner_pair.public_key().as_ref().to_vec();
        let (owner_kid, _) = authz::enroll_from_cli(
            &f.state.dir,
            "owner",
            "ed25519",
            &STANDARD.encode(&owner_pub),
            "legacy-owner",
            &[
                "history.read".into(),
                "session.write".into(),
                "session.start".into(),
                "session.reopen".into(),
            ],
        )
        .unwrap();
        // An agent key, which must never gain an owner-only cap.
        let agent_pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let agent_pair = ring::signature::Ed25519KeyPair::from_pkcs8(agent_pkcs8.as_ref()).unwrap();
        let agent_pub = agent_pair.public_key().as_ref().to_vec();
        let (agent_kid, _) = authz::enroll_from_cli(
            &f.state.dir,
            "agent",
            "ed25519",
            &STANDARD.encode(&agent_pub),
            "agent",
            &[format!(
                "session.write:{}",
                uuid::Uuid::new_v4().hyphenated()
            )],
        )
        .unwrap();

        // No owner cookie → UNAUTHORIZED.
        let r = client
            .post(format!("{}/api/trust/upgrade", f.base))
            .header("Origin", &f.base)
            .json(&json!({"kid": owner_kid, "grants": ["session.pr_comment"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);

        let cookie = cookie(&f).await;

        // Unknown cap → BAD_REQUEST, nothing added.
        let r = client
            .post(format!("{}/api/trust/upgrade", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&json!({"kid": owner_kid, "grants": ["session.write"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);

        // The obsolete standalone pr_sync cap is no longer upgradable: PR
        // refresh follows session.write, which the legacy owner already
        // holds.
        let r = client
            .post(format!("{}/api/trust/upgrade", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&json!({"kid": owner_kid, "grants": ["session.pr_sync"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);

        // Agent credential → refused.
        let r = client
            .post(format!("{}/api/trust/upgrade", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&json!({"kid": agent_kid, "grants": ["passkey.manage"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 409);

        // Owner credential is upgraded exactly with the requested owner-only caps.
        let r = client
            .post(format!("{}/api/trust/upgrade", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&json!({
                "kid": owner_kid,
                "grants": ["session.pr_comment", "session.manage_sharing", "passkey.manage"],
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body: Value = r.json().await.unwrap();
        let added: Vec<String> = body["added"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert!(added.contains(&"session.pr_comment".into()));
        assert!(added.contains(&"session.manage_sharing".into()));

        let store = super::super::authz::store::Store::open(&f.state.dir).unwrap();
        let grants: Vec<(String, String)> = store
            .connection()
            .prepare("SELECT cap, session_id FROM grants WHERE cred_id=?1 ORDER BY cap")
            .unwrap()
            .query_map([&owner_kid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(grants.contains(&("session.pr_comment".into(), "*".into())));
        assert!(grants.contains(&("session.manage_sharing".into(), "*".into())));
        let ceiling: String = store
            .connection()
            .query_row(
                "SELECT ceiling FROM credentials WHERE cred_id=?1",
                [&owner_kid],
                |r| r.get(0),
            )
            .unwrap();
        assert!(ceiling.contains("session.pr_comment"));
        assert!(ceiling.contains("session.manage_sharing"));
        assert!(ceiling.contains("passkey.manage"));
        assert!(grants.contains(&("passkey.manage".into(), "*".into())));

        // Re-running is a no-op: nothing new is added.
        let r = client
            .post(format!("{}/api/trust/upgrade", f.base))
            .header("Origin", &f.base)
            .header("Cookie", &cookie)
            .json(&json!({
                "kid": owner_kid,
                "grants": ["session.pr_comment"],
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["added"], json!(Vec::<String>::new()));
    }

    #[tokio::test]
    async fn ed25519_trust_only_allows_project_scoped_read_only_agent() {
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let client = reqwest::Client::new();
        let pub_bytes = [7u8; 32];
        let pub_b64 = STANDARD.encode(pub_bytes);
        let kid = key_id(&pub_bytes);
        let project_id = "11111111-2222-4333-8444-555555555555";
        let mut projects = super::super::projects::Projects::open(&f.state.dir).unwrap();
        projects
            .create_with_id(Some(project_id), "Alpha", None, None)
            .unwrap();

        let post_trust = |body: Value| {
            client
                .post(format!("{}/api/trust", f.base))
                .header("Origin", &f.base)
                .header("Cookie", &cookie)
                .json(&body)
        };

        // Owner kind with ed25519 is refused.
        assert_eq!(
            post_trust(json!({
                "kid": kid,
                "public_key": pub_b64,
                "label": "bob@acme.dev",
                "compared": true,
                "kind": "owner",
                "alg": "ed25519",
                "grants": ["history.read"],
            }))
            .send()
            .await
            .unwrap()
            .status(),
            400
        );

        // session.write with ed25519 agent is refused.
        assert_eq!(
            post_trust(json!({
                "kid": kid,
                "public_key": pub_b64,
                "label": "bob@acme.dev",
                "compared": true,
                "kind": "agent",
                "alg": "ed25519",
                "grants": [format!("history.read:project:{project_id}"), format!("session.write:project:{project_id}")],
            }))
            .send()
            .await
            .unwrap()
            .status(),
            400
        );

        // Non-project session scope with ed25519 agent is refused.
        assert_eq!(
            post_trust(json!({
                "kid": kid,
                "public_key": pub_b64,
                "label": "bob@acme.dev",
                "compared": true,
                "kind": "agent",
                "alg": "ed25519",
                "grants": ["history.read:22222222-2222-4222-8222-222222222222"],
            }))
            .send()
            .await
            .unwrap()
            .status(),
            400
        );

        // Valid project-scoped read-only ed25519 agent succeeds.
        let ok = post_trust(json!({
            "kid": kid,
            "public_key": pub_b64,
            "label": "bob@acme.dev",
            "compared": true,
            "kind": "agent",
            "alg": "ed25519",
            "grants": [format!("history.read:project:{project_id}")],
        }))
        .send()
        .await
        .unwrap();
        assert_eq!(ok.status(), 200);
        let resp: Value = ok.json().await.unwrap();
        assert_eq!(resp["kid"], kid);
    }

    #[tokio::test]
    async fn terminal_upgrade_requires_owner_and_exact_origin() {
        use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue};
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let url = format!(
            "{}/api/terminal/00000000-0000-0000-0000-000000000001",
            f.base.replace("http:", "ws:")
        );
        for (origin, credential, expected) in [
            (f.base.as_str(), "", 401),
            ("https://evil.example", cookie.as_str(), 403),
            ("", cookie.as_str(), 403),
        ] {
            let mut request = url.clone().into_client_request().unwrap();
            request
                .headers_mut()
                .insert("Origin", HeaderValue::from_str(origin).unwrap());
            request
                .headers_mut()
                .insert("Cookie", HeaderValue::from_str(credential).unwrap());
            match tokio_tungstenite::connect_async(request).await {
                Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                    assert_eq!(response.status().as_u16(), expected)
                }
                _ => panic!("unauthorized terminal upgrade was not refused"),
            }
        }
    }
    #[tokio::test]
    async fn terminal_websocket_roundtrips_directly_to_owner_socket() {
        use tokio_tungstenite::tungstenite::{
            client::IntoClientRequest, http::HeaderValue, Message as WsMessage,
        };
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let listener = tokio::net::UnixListener::bind(f.state.dir.join("host.sock")).unwrap();
        let host = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert!(matches!(
                read_message::<_, ClientMessage>(&mut socket).await.unwrap(),
                ClientMessage::LocalTerminal { .. }
            ));
            let frame = super::super::protocol::Frame {
                cols: 80,
                rows: 24,
                b64: STANDARD.encode(b"prompt"),
                kind: conversations_core::terminal::PtyFrameKind::Snapshot,
            };
            write_message(&mut socket, &ServerMessage::TerminalFrame { frame })
                .await
                .unwrap();
            let input: LocalTerminalInput = read_message(&mut socket).await.unwrap();
            match input {
                LocalTerminalInput::Input { b64 } => {
                    assert_eq!(STANDARD.decode(b64).unwrap(), b"hello\r\x1b\x03")
                }
                _ => panic!("wrong input"),
            }
            assert!(matches!(
                read_message::<_, LocalTerminalInput>(&mut socket)
                    .await
                    .unwrap(),
                LocalTerminalInput::Resize {
                    cols: 120,
                    rows: 40
                }
            ));
        });
        let mut request = format!(
            "{}/api/terminal/00000000-0000-0000-0000-000000000001",
            f.base.replace("http:", "ws:")
        )
        .into_client_request()
        .unwrap();
        request
            .headers_mut()
            .insert("Origin", HeaderValue::from_str(&f.base).unwrap());
        request
            .headers_mut()
            .insert("Cookie", HeaderValue::from_str(&cookie).unwrap());
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let message = ws.next().await.unwrap().unwrap();
        let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_eq!(
            STANDARD
                .decode(frame["frame"]["b64"].as_str().unwrap())
                .unwrap(),
            b"prompt"
        );
        ws.send(WsMessage::Text(
            serde_json::to_string(&LocalTerminalInput::Input {
                b64: STANDARD.encode(b"hello\r\x1b\x03"),
            })
            .unwrap(),
        ))
        .await
        .unwrap();
        ws.send(WsMessage::Text(
            serde_json::to_string(&LocalTerminalInput::Resize {
                cols: 120,
                rows: 40,
            })
            .unwrap(),
        ))
        .await
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), host)
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
                .await
                .is_ok()
        );
    }
    #[tokio::test]
    async fn shared_spa_owner_api_lists_pages_and_never_serves_html_for_api_errors() {
        let f = fixture().await;
        let client = reqwest::Client::new();
        let marker: Value = client
            .get(format!("{}/api/local", f.base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(marker, json!({"local":true,"authenticated":false}));
        assert_eq!(
            client
                .get(format!("{}/api/local/sessions", f.base))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        let cookie = cookie(&f).await;
        let mut store = Store::open(&f.state.dir).unwrap();
        for suffix in [1, 2] {
            store
                .insert_session(
                    &super::super::authz::sessions::LocalSession {
                        session_id: format!("00000000-0000-0000-0000-{suffix:012}"),
                        agent: conversations_core::AgentKind::Codex,
                        cwd: "/work/project".into(),
                        resume_id: None,
                        launcher: Default::default(),
                        adk_statusline: false,
                    },
                    "adopted",
                )
                .unwrap();
        }
        let first: Value = client
            .get(format!("{}/api/local/sessions?limit=1", f.base))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(first["kind"], "sessions");
        assert_eq!(first["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(first["sessions"][0]["running"], false);
        let mut next = reqwest::Url::parse(&format!("{}/api/local/sessions", f.base)).unwrap();
        next.query_pairs_mut()
            .append_pair("after", first["next"].as_str().unwrap())
            .append_pair("limit", "1");
        let second: Value = client
            .get(next)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(first["sessions"][0]["id"], second["sessions"][0]["id"]);
        assert!(second["next"].is_null());
        let history: Value = client
            .get(format!(
                "{}/api/local/sessions/{}/history?digest=true",
                f.base,
                first["sessions"][0]["id"].as_str().unwrap()
            ))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(history, json!({"kind":"history","items":[],"next":null}));
        let active: Value = client
            .get(format!("{}/api/local/sessions?running_only=true", f.base))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(active, json!({"kind":"sessions","sessions":[],"next":null}));
        let missing = client
            .get(format!("{}/api/unknown", f.base))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);
        assert!(missing.headers()["content-type"]
            .to_str()
            .unwrap()
            .contains("application/json"));
        if !SPA_ASSETS.is_empty() {
            let page = client
                .get(format!("{}/private/example", f.base))
                .send()
                .await
                .unwrap();
            assert_eq!(page.status(), 200);
            assert_eq!(
                page.bytes().await.unwrap().as_ref(),
                SPA_ASSETS
                    .iter()
                    .find(|(name, _)| *name == "/index.html")
                    .unwrap()
                    .1
            );
        }
    }
    #[tokio::test]
    async fn shared_spa_start_reopen_and_reply_stay_on_owner_socket() {
        use super::super::protocol::LocalAction;
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let listener = tokio::net::UnixListener::bind(f.state.dir.join("host.sock")).unwrap();
        let host = tokio::spawn(async move {
            for expected in ["start", "reopen", "reply", "end"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let message: ClientMessage = read_message(&mut socket).await.unwrap();
                let action = match message {
                    ClientMessage::LocalAction { action } => action,
                    _ => panic!("not an owner action"),
                };
                match (expected, action) {
                    (
                        "start",
                        LocalAction::Start {
                            agent: conversations_core::AgentKind::Codex,
                            ..
                        },
                    ) => {}
                    ("reopen", LocalAction::Reopen { .. }) => {}
                    ("end", LocalAction::End { .. }) => {}
                    ("reply", LocalAction::Reply { text, .. }) => assert_eq!(text, "hello"),
                    _ => panic!("wrong action"),
                }
                write_message(
                    &mut socket,
                    &ServerMessage::Started {
                        id: "test".into(),
                        terminal_exited: false,
                    },
                )
                .await
                .unwrap();
            }
        });
        let id = "00000000-0000-0000-0000-000000000001";
        for (path, body) in [
            (
                "/api/local/start".to_owned(),
                json!({"session":id,"agent":"codex"}),
            ),
            (format!("/api/local/sessions/{id}/reopen"), json!({})),
            (
                format!("/api/local/sessions/{id}/reply"),
                json!({"text":"hello"}),
            ),
            (format!("/api/local/sessions/{id}/end"), json!({})),
        ] {
            let response: Value = reqwest::Client::new()
                .post(format!("{}{path}", f.base))
                .header("Cookie", &cookie)
                .header("Origin", &f.base)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(response["status"], "executed");
        }
        host.await.unwrap();
    }
    #[tokio::test]
    async fn local_preferences_persist_without_changing_launch_settings() {
        if !super::super::test_support::isolated("commands::local_host::web::tests::local_preferences_persist_without_changing_launch_settings", &[]) {return;}
        let f = fixture().await;
        let cookie = cookie(&f).await;
        let mut settings = super::super::settings::Settings::default();
        settings.launch.claude_skip_permissions = true;
        settings.save().unwrap();
        let prefs = json!({"container_paths":["/work"],"default_agent":"codex","inline_code_colors":{"palette":[1,7],"rgb":[1193046]}});
        let response = reqwest::Client::new()
            .put(format!("{}/api/local/preferences", f.base))
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&prefs)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let read: Value = reqwest::Client::new()
            .get(format!("{}/api/local/preferences", f.base))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            read,
            json!({
                "container_paths": ["/work"],
                "default_agent": "codex",
                "inline_code_colors": {"palette": [1, 7], "rgb": [1193046]},
                "fullscreen_pr_rail": true,
                "fullscreen_linear_rail": true,
                "fullscreen_tab_position": "top"
            })
        );
        let saved = super::super::settings::Settings::load(&f.state.dir).unwrap();
        assert!(saved.launch.claude_skip_permissions);
        assert_eq!(saved.ui.default_agent, conversations_core::AgentKind::Codex);
        assert!(saved.ui.fullscreen_pr_rail);
        assert!(saved.ui.fullscreen_linear_rail);
        assert_eq!(
            saved.ui.fullscreen_tab_position,
            conversations_core::FullscreenTabPosition::Top
        );

        // Toggle fullscreen rails off and move tabs left; confirm a partial PUT preserves them.
        let disable_resp = reqwest::Client::new()
            .put(format!("{}/api/local/preferences", f.base))
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&json!({
                "container_paths": ["/work"],
                "default_agent": "codex",
                "fullscreen_pr_rail": false,
                "fullscreen_linear_rail": false,
                "fullscreen_tab_position": "left"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(disable_resp.status(), 200);
        let omit_resp: Value = reqwest::Client::new()
            .put(format!("{}/api/local/preferences", f.base))
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&prefs)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(omit_resp["fullscreen_pr_rail"], json!(false));
        assert_eq!(omit_resp["fullscreen_linear_rail"], json!(false));
        assert_eq!(omit_resp["fullscreen_tab_position"], json!("left"));

        // Invalid fullscreen_tab_position is rejected.
        let invalid_resp = reqwest::Client::new()
            .put(format!("{}/api/local/preferences", f.base))
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&json!({
                "container_paths": ["/work"],
                "default_agent": "codex",
                "fullscreen_tab_position": "bottom"
            }))
            .send()
            .await
            .unwrap();
        assert!(invalid_resp.status().is_client_error());
    }
    #[tokio::test]
    async fn owner_communication_endpoint_requires_cookie_and_known_session() {
        let f = fixture().await;
        let client = reqwest::Client::new();
        let cookie = cookie(&f).await;
        let id = uuid::Uuid::new_v4().to_string();
        Store::open(&f.state.dir)
            .unwrap()
            .insert_session(
                &super::super::authz::sessions::LocalSession {
                    session_id: id.clone(),
                    agent: conversations_core::AgentKind::Claude,
                    cwd: "/fixture".into(),
                    resume_id: None,
                    launcher: Default::default(),
                    adk_statusline: false,
                },
                "adopted",
            )
            .unwrap();
        let url = format!("{}/api/local/sessions/{id}/communications?limit=32", f.base);
        assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
        let response = client
            .get(&url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let value: Value = response.json().await.unwrap();
        assert_eq!(value["kind"], "communications");
        assert_eq!(value["exchanges"], json!([]));
        let missing = client
            .get(format!(
                "{}/api/local/sessions/{}/communications",
                f.base,
                uuid::Uuid::new_v4()
            ))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 400);
    }

    #[tokio::test]
    async fn owner_attention_is_durable_idempotent_and_never_enters_the_agent_inbox() {
        let f = fixture().await;
        let client = reqwest::Client::new();
        let cookie = cookie(&f).await;
        let id = uuid::Uuid::new_v4().to_string();
        let mut store = Store::open(&f.state.dir).unwrap();
        store
            .insert_session(
                &super::super::authz::sessions::LocalSession {
                    session_id: id.clone(),
                    agent: conversations_core::AgentKind::Claude,
                    cwd: "/tmp".into(),
                    resume_id: None,
                    launcher: Default::default(),
                    adk_statusline: false,
                },
                "adopted",
            )
            .unwrap();
        let kid = store
            .enroll(
                authz::store::Kind::Owner,
                Alg::Ed25519,
                &[49; 32],
                "Alex",
                &[authz::store::Grant::parse(&format!("history.read:{id}")).unwrap()],
            )
            .unwrap();
        let url = format!("{}/api/local/sessions/{id}/attention", f.base);
        let request = json!({"recipient":{"kind":"credential","kid":kid},"message":"Please inspect the result","idempotency_key":uuid::Uuid::new_v4().to_string()});
        assert_eq!(
            client
                .post(&url)
                .header("Origin", &f.base)
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            client
                .post(&url)
                .header("Cookie", &cookie)
                .header("Origin", "https://evil.example")
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            client
                .get(format!("{}/api/local/notifications", f.base))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        for _ in 0..2 {
            let response = client
                .post(&url)
                .header("Cookie", &cookie)
                .header("Origin", &f.base)
                .json(&request)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(
                response.json::<Value>().await.unwrap()["status"],
                "executed"
            );
        }
        let conn = rusqlite::Connection::open(f.state.dir.join("authz.db")).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM human_notifications", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM agent_inbox", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let mut changed = request.clone();
        changed["message"] = json!("Different body");
        let result: Value = client
            .post(&url)
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&changed)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["status"], "refused");
    }

    #[tokio::test]
    async fn owner_pr_cache_reads_and_unlinks_without_remote_requests() {
        use super::super::{authz::sessions::LocalSession, pr_metadata};
        let f = fixture().await;
        let id = uuid::Uuid::new_v4().to_string();
        Store::open(&f.state.dir)
            .unwrap()
            .insert_session(
                &LocalSession {
                    session_id: id.clone(),
                    agent: conversations_core::AgentKind::Claude,
                    cwd: "/tmp".into(),
                    resume_id: None,
                    launcher: Default::default(),
                    adk_statusline: false,
                },
                "adopted",
            )
            .unwrap();
        let status = crate::commands::gh::PrStatus {
            state: "OPEN".into(),
            merged: false,
            draft: false,
            title: "Local cached PR".into(),
            review_decision: None,
        };
        pr_metadata::save(
            &f.state.dir,
            &id,
            "octo",
            "repo",
            7,
            Some(&status),
            &[],
            true,
        )
        .unwrap();
        let client = reqwest::Client::new();
        let cookie = cookie(&f).await;
        let url = format!("{}/api/local/sessions/{id}/prs", f.base);
        assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
        let value: Value = client
            .get(&url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["kind"], "pr_cache");
        let body: Value =
            serde_json::from_slice(&STANDARD.decode(value["b64"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(body["prs"][0]["status"]["title"], "Local cached PR");
        let target = json!({"owner":"octo","repo":"repo","number":7});
        assert_eq!(
            client
                .post(format!("{url}/sync"))
                .header("Cookie", &cookie)
                .header("Origin", "https://evil.example")
                .json(&target)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let value: Value = client
            .post(format!("{url}/unlink"))
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&target)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["status"], "executed");
        let value: Value = client
            .get(&url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(
                &STANDARD.decode(value["b64"].as_str().unwrap()).unwrap()
            )
            .unwrap(),
            json!({"prs":[],"comments":[]})
        );
    }

    #[tokio::test]
    async fn owner_access_keeps_publication_explicit_and_grants_within_ceiling() {
        use super::super::authz::{
            sessions::LocalSession,
            store::{Grant, Kind},
        };
        use conversations_core::{AgentKind, AgentLauncher};
        let f = fixture().await;
        let client = reqwest::Client::new();
        let cookie = cookie(&f).await;
        let id = uuid::Uuid::new_v4().to_string();
        let mut store = Store::open(&f.state.dir).unwrap();
        store
            .insert_session(
                &LocalSession {
                    session_id: id.clone(),
                    agent: AgentKind::Claude,
                    cwd: "/tmp".into(),
                    resume_id: Some(id.clone()),
                    launcher: AgentLauncher::default(),
                    adk_statusline: false,
                },
                "adopted",
            )
            .unwrap();
        let kid = store
            .enroll(
                Kind::Owner,
                Alg::Ed25519,
                &[42; 32],
                "Reader",
                &[Grant::parse("ceiling:history.read").unwrap()],
            )
            .unwrap();
        let base = format!("{}/api/local/sessions/{id}", f.base);
        let response = client
            .get(format!("{base}/publication"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let value: Value = response.json().await.unwrap();
        let detail: Value = serde_json::from_str(value["detail"].as_str().unwrap()).unwrap();
        assert_eq!(detail["state"], "private");
        for (cap, expected) in [
            ("history.read", "executed"),
            ("session.write", "refused"),
            ("session.manage_sharing", "refused"),
        ] {
            let value: Value = client
                .post(format!("{base}/grants/add"))
                .header("Cookie", &cookie)
                .header("Origin", &f.base)
                .json(&json!({"recipient":kid,"caps":[cap]}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(value["status"], expected, "{value}");
        }
        let host_reader = store
            .enroll(
                Kind::Owner,
                Alg::Ed25519,
                &[43; 32],
                "Host reader",
                &[Grant::parse("history.read").unwrap()],
            )
            .unwrap();
        let value: Value = client
            .post(format!("{base}/grants/remove"))
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&json!({"recipient":host_reader,"caps":["history.read"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["status"], "refused");
        assert!(value["detail"].as_str().unwrap().contains("host-wide"));
        let grants: Value = client
            .get(format!("{base}/grants"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let reader = grants["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kid"] == kid)
            .unwrap();
        assert_eq!(
            reader["grants"],
            json!([{"cap":"history.read","session":id}])
        );
        assert!(reader.get("public_key").is_none());
        let request = || {
            client
                .post(format!("{base}/grants/remove"))
                .json(&json!({"recipient":kid,"caps":["history.read"]}))
        };
        assert_eq!(
            request()
                .header("Origin", &f.base)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            request()
                .header("Cookie", &cookie)
                .header("Origin", "https://evil.example")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let value: Value = request()
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(value["status"], "executed");
        assert!(value["detail"]
            .as_str()
            .unwrap()
            .contains("interruption unavailable"));
        let mut history = super::super::history::History::open(&f.state.dir).unwrap();
        let message = conversations_core::parse_line(&json!({"type":"user","uuid":"local-test-turn","sessionId":id,
            "timestamp":"2026-11-02T10:00:00Z","message":{"role":"user","content":"Isolated publication fixture"}})).unwrap();
        history
            .ingest(
                &id,
                &super::super::history::Source {
                    agent: AgentKind::Claude,
                    native_id: id.clone(),
                    origin: "fixture".into(),
                },
                &[message],
            )
            .unwrap();
        for (path, body, phase) in [
            (
                "share",
                json!({"audience":{"visibility":"restricted","emails":["reader@example.com"]}}),
                "syncing",
            ),
            ("unshare", json!({}), "deletion_pending"),
        ] {
            let value: Value = client
                .post(format!("{base}/publication/{path}"))
                .header("Cookie", &cookie)
                .header("Origin", &f.base)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(value["status"], "executed", "{value}");
            assert_eq!(value["detail"], phase);
        }
        assert_eq!(history.messages(&id, 10).unwrap().len(), 1);
        assert_eq!(
            super::super::publication::status(&f.state.dir, &id)
                .unwrap()
                .state,
            super::super::publication::State::DeletionPending
        );
    }
    #[tokio::test]
    async fn local_upload_requires_owner_and_forwards_exact_unicode_files_with_receipt() {
        let f = fixture().await;
        let client = reqwest::Client::new();
        let id = "00000000-0000-0000-0000-000000000001";
        let url = format!("{}/api/local/sessions/{id}/transfer", f.base);
        let body = json!({"transfer":"0123456789abcdef0123456789abcdef","content":{"kind":"files","files":[{"name":"Résumé.txt","b64":STANDARD.encode(vec![b'x';256*1024])}]}});
        assert_eq!(
            client
                .post(&url)
                .header("Origin", &f.base)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        let cookie = cookie(&f).await;
        assert_eq!(
            client
                .post(&url)
                .header("Cookie", &cookie)
                .header("Origin", "https://evil.example")
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let listener = tokio::net::UnixListener::bind(f.state.dir.join("host.sock")).unwrap();
        let host = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request: Value = read_message(&mut socket).await.unwrap();
            assert_eq!(request["type"], "local_transfer");
            assert_eq!(request["session"], id);
            assert_eq!(request["content"]["files"][0]["name"], "Résumé.txt");
            let bytes = STANDARD
                .decode(request["content"]["files"][0]["b64"].as_str().unwrap())
                .unwrap();
            assert_eq!(bytes.len(), 256 * 1024);
            assert!(bytes.iter().all(|b| *b == b'x'));
            write_message(
                &mut socket,
                &json!({"type":"local_transfer_result","status":"delivered"}),
            )
            .await
            .unwrap();
        });
        let response = client
            .post(&url)
            .header("Cookie", &cookie)
            .header("Origin", &f.base)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"status":"delivered"})
        );
        host.await.unwrap();
    }
}
