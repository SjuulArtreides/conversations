//! Account-key discovery only. Publication never grants authority on any host.
use crate::{
    error::{AppError, Result},
    identity::CurrentUser,
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use chrono::{DateTime, Utc};
use conversations_core::host_relay::verify_machine_card;
use ring::{digest, signature};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DOMAIN: &str = "conversations-browser-key/v1\n";
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserKey {
    pub kid: String,
    pub alg: String,
    pub public_key: String,
    pub label: String,
    pub created_at: DateTime<Utc>,
    /// Tied to the host whose signed machine card named it: that host's
    /// current agent key. Older keys and browser keys are not tied.
    #[serde(default)]
    pub linked: bool,
}
#[derive(Debug, Clone)]
pub struct Challenge {
    pub challenge: String,
    pub user_email: String,
    pub payload: String,
    pub expires_at: i64,
}
#[derive(Deserialize)]
struct Search {
    q: Option<String>,
    limit: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Begin {
    public_key: String,
    label: String,
    #[serde(default)]
    alg: Option<String>,
}
fn default_alg() -> String {
    "es256".into()
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Statement {
    v: u8,
    purpose: String,
    user_email: String,
    #[serde(default = "default_alg")]
    alg: String,
    public_key: String,
    kid: String,
    label: String,
    challenge: String,
    expires_at: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    challenge: String,
    signature: String,
}
fn owner(user: Option<String>) -> Result<String> {
    user.ok_or_else(|| AppError::Unauthorized("Sign in to view or publish browser keys".into()))
}
fn invalid() -> AppError {
    AppError::BadRequest("Invalid, expired or already used browser key proof".into())
}

async fn directory(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(search): Query<Search>,
) -> Result<Json<Value>> {
    owner(user)?;
    let users = state
        .repo
        .search_users(
            search.q.as_deref().map(str::trim).filter(|q| !q.is_empty()),
            search.limit.unwrap_or(20),
        )
        .await?;
    let mut entries = Vec::with_capacity(users.len());
    for user in users {
        let keys = state.repo.browser_keys(&user.email).await?;
        entries.push(json!({"email":user.email,"display_name":user.display_name,"keys":keys}));
    }
    Ok(Json(json!({"users":entries})))
}
async fn begin(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Json(input): Json<Begin>,
) -> Result<Json<Value>> {
    let email = owner(user)?;
    let alg = match input.alg.as_deref() {
        None | Some("es256") => "es256",
        Some("ed25519") => "ed25519",
        Some(_) => return Err(invalid()),
    };
    let public = STANDARD.decode(&input.public_key).map_err(|_| invalid())?;
    let valid_key = match alg {
        "es256" => public.len() == 65 && public[0] == 4,
        "ed25519" => public.len() == 32,
        _ => false,
    };
    if !valid_key
        || input.label.trim().is_empty()
        || input.label.len() > 80
        || input.label.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    let challenge = uuid::Uuid::new_v4().simple().to_string();
    let expires_at = Utc::now().timestamp() + 300;
    let payload = serde_json::to_string(&Statement {
        v: 1,
        purpose: if alg == "ed25519" {
            "publish_agent_key".into()
        } else {
            "publish_browser_key".into()
        },
        user_email: email.clone(),
        alg: alg.into(),
        public_key: STANDARD.encode(&public),
        kid: URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, &public).as_ref()),
        label: input.label.trim().into(),
        challenge: challenge.clone(),
        expires_at,
    })?;
    state
        .repo
        .save_browser_key_challenge(&Challenge {
            challenge: challenge.clone(),
            user_email: email,
            payload: payload.clone(),
            expires_at,
        })
        .await?;
    Ok(Json(json!({"challenge":challenge,"payload":payload})))
}
async fn finish(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Json(input): Json<Finish>,
) -> Result<Json<Value>> {
    let email = owner(user)?;
    let now = Utc::now().timestamp();
    let c = state
        .repo
        .browser_key_challenge(&input.challenge, &email, now)
        .await?
        .ok_or_else(invalid)?;
    let statement: Statement = serde_json::from_str(&c.payload)?;
    let public = STANDARD
        .decode(&statement.public_key)
        .map_err(|_| invalid())?;
    let sig = URL_SAFE_NO_PAD
        .decode(&input.signature)
        .map_err(|_| invalid())?;
    let verifier: &'static dyn signature::VerificationAlgorithm = match statement.alg.as_str() {
        "es256" => &signature::ECDSA_P256_SHA256_FIXED,
        "ed25519" => &signature::ED25519,
        _ => return Err(invalid()),
    };
    signature::UnparsedPublicKey::new(verifier, &public)
        .verify(format!("{DOMAIN}{}", c.payload).as_bytes(), &sig)
        .map_err(|_| invalid())?;
    let key = BrowserKey {
        kid: statement.kid,
        alg: statement.alg,
        public_key: statement.public_key,
        label: statement.label,
        created_at: Utc::now(),
        linked: false,
    };
    let host_id = (key.alg == "ed25519")
        .then(|| card_host(&state, &email, &public))
        .flatten();
    let linked = state
        .repo
        .publish_browser_key(&c, &key, host_id.as_deref(), now)
        .await?
        .ok_or_else(invalid)?;
    let key = BrowserKey { linked, ..key };
    Ok(Json(json!({"key":key})))
}

/// The one host connected for `email` right now whose machine card, signed by
/// the identity key it proved when connecting, carries `agent_key`. A card
/// proves only what its host signed, so two hosts naming the key tie it to none.
fn card_host(state: &AppState, email: &str, agent_key: &[u8]) -> Option<String> {
    let mut hosts = state
        .host_relay
        .attached_by(email)
        .into_iter()
        .filter_map(|host| {
            let key = URL_SAFE_NO_PAD.decode(&host.key).ok()?;
            let card = verify_machine_card(&key, host.card.as_ref()?).ok()?;
            (card.host_id == host.id && card.agent_key == agent_key).then_some(host.id)
        });
    let host = hosts.next()?;
    hosts.next().is_none().then_some(host)
}

async fn remove(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(kid): Path<String>,
) -> Result<StatusCode> {
    let email = owner(user)?;
    if state.repo.delete_browser_key(&email, &kid).await? {
        tracing::info!(kid = %kid, "published key removed by its owner");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound)
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/user-keys", get(directory).post(finish))
        .route("/api/user-keys/challenge", post(begin))
        .route("/api/user-keys/{kid}", delete(remove))
}
