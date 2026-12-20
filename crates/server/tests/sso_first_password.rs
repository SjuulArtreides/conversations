//! On a server with Google sign-in, a password can only be set after signing
//! in with Google: `POST /auth/register` refuses everyone, and the signed-in
//! `POST /auth/password` sets the password of the session's own account.
//!
//! No test reaches Google. The router is built with an OIDC client made from a
//! static discovery document, and a Google-established session is produced by
//! `auth::complete_google_login`, the step the callback runs once it has
//! verified the ID token, on a session in the app's own session store.

use std::sync::Arc;

use axum::body::Body;
use axum::http::header::SET_COOKIE;
use axum::http::{Request, StatusCode};
use axum::Router;
use conversations_server::auth::{self, oidc, OidcClient};
use conversations_server::config::SignupEmailConfig;
use conversations_server::{build_router_with_oidc_client, AppState, Config, SqliteRepo};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use tower_sessions::Session;

const ADMIN: &str = "admin@example.com";

struct TempDb {
    path: std::path::PathBuf,
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(format!("{}-wal", self.path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.path.display()));
    }
}

fn with_google(config: &mut Config) {
    config.google_client_id = Some("test-client".into());
    config.google_client_secret = Some("test-client-secret".into());
    config.oidc_redirect_url = Some("https://conversations.invalid/auth/callback".into());
}

/// An OIDC client for the configured Google settings, built from a static
/// discovery document whose endpoints do not resolve.
fn offline_oidc_client(config: &Config) -> OidcClient {
    let metadata = serde_json::from_value(json!({
        "issuer": "https://idp.invalid",
        "authorization_endpoint": "https://idp.invalid/authorize",
        "token_endpoint": "https://idp.invalid/token",
        "jwks_uri": "https://idp.invalid/jwks",
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
    }))
    .unwrap();
    OidcClient(Arc::new(
        oidc::google_client_from_metadata(config, metadata).unwrap(),
    ))
}

/// The real auth router on a fresh database, with password auth on and
/// `configure` applied on top.
async fn server(configure: impl FnOnce(&mut Config)) -> (Router, AppState, TempDb) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("conv-it-sso-{nanos}-{n}.sqlite"));
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let repo = SqliteRepo::connect(&url).await.expect("connect + migrate");
    let mut config = Config {
        auth_enabled: true,
        password_auth_enabled: true,
        initial_admin_emails: vec![ADMIN.to_string()],
        ..Config::default()
    };
    configure(&mut config);
    let state = AppState::new(Arc::new(repo), Arc::new(config));
    let client = state
        .config
        .google_configured()
        .then(|| offline_oidc_client(&state.config));
    let app = build_router_with_oidc_client(state.clone(), client)
        .await
        .expect("build auth router");
    (app, state, TempDb { path })
}

/// The cookie of a session established the way the Google callback does it
/// after verifying the ID token.
async fn google_session(state: &AppState, email: &str) -> String {
    let store = state.repo.session_store().await.unwrap();
    let session = Session::new(None, Arc::new(store), None);
    auth::complete_google_login(state, &session, email, Some("Google User"))
        .await
        .unwrap();
    session.save().await.unwrap();
    format!("conversations.sid={}", session.id().unwrap())
}

/// Give `email` an account with `password`, as an earlier registration would.
async fn seed_password(state: &AppState, email: &str, password: &str) {
    state.repo.upsert_user(email, None).await.unwrap();
    let hash = bcrypt::hash(password, 4).unwrap();
    state.repo.set_password(email, &hash).await.unwrap();
}

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut request = Request::builder().uri(uri);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    request.body(Body::empty()).unwrap()
}

fn post(uri: &str, cookie: Option<&str>, body: Value) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    request.body(Body::from(body.to_string())).unwrap()
}

async fn send(app: &Router, request: Request<Body>) -> axum::response::Response {
    app.clone().oneshot(request).await.unwrap()
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn status(app: &Router, request: Request<Body>) -> StatusCode {
    send(app, request).await.status()
}

/// Log in with a password and return the session cookie, or `None` when the
/// credentials are refused.
async fn password_login(app: &Router, email: &str, password: &str) -> Option<String> {
    let response = send(
        app,
        post(
            "/auth/login",
            None,
            json!({ "email": email, "password": password }),
        ),
    )
    .await;
    if response.status() == StatusCode::UNAUTHORIZED {
        return None;
    }
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
    Some(cookie.split(';').next().unwrap().to_string())
}

async fn password_hash(state: &AppState, email: &str) -> Option<String> {
    let (_, hash) = state.repo.get_user_with_password(email).await.unwrap()?;
    hash
}

async fn auth_config(app: &Router, cookie: Option<&str>) -> Value {
    let response = send(app, get("/api/auth/config", cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    body_json(response).await
}

#[tokio::test]
async fn google_server_refuses_unauthenticated_registration() {
    let (app, state, _db) = server(with_google).await;
    state
        .repo
        .upsert_user("sso-only@example.com", Some("SSO Only"))
        .await
        .unwrap();
    seed_password(&state, "has-password@example.com", "existing-password").await;
    let version_before = state
        .repo
        .get_user_auth_version("sso-only@example.com")
        .await
        .unwrap();

    let mut refusals = Vec::new();
    for email in [
        "new@example.com",
        "sso-only@example.com",
        "has-password@example.com",
        ADMIN,
    ] {
        let response = send(
            &app,
            post(
                "/auth/register",
                None,
                json!({ "email": email, "password": "attacker-password" }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{email}");
        assert!(
            response.headers().get(SET_COOKIE).is_none(),
            "{email}: a refused registration must not issue a session"
        );
        refusals.push(body_json(response).await);
    }

    // One answer for every case, and it tells a CLI user what to do instead.
    assert!(refusals.iter().all(|body| body == &refusals[0]));
    let message = refusals[0]["error"].as_str().unwrap();
    assert!(message.contains("sign in with Google"), "{message}");
    assert!(message.contains("Settings"), "{message}");

    // Nothing was created or changed.
    assert!(state
        .repo
        .get_user_with_password("new@example.com")
        .await
        .unwrap()
        .is_none());
    assert_eq!(password_hash(&state, "sso-only@example.com").await, None);
    assert_eq!(
        state
            .repo
            .get_user_auth_version("sso-only@example.com")
            .await
            .unwrap(),
        version_before
    );
    assert!(
        password_login(&app, "sso-only@example.com", "attacker-password")
            .await
            .is_none()
    );
    assert!(
        password_login(&app, "has-password@example.com", "existing-password")
            .await
            .is_some()
    );
}

#[tokio::test]
async fn set_password_requires_a_google_established_session() {
    let (app, state, _db) = server(with_google).await;
    let email = "dev@example.com";
    seed_password(&state, email, "old-password").await;
    let body = json!({ "password": "new-password" });

    // No session.
    let response = send(&app, post("/auth/password", None, body.clone())).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // A session that proved only a password.
    let password_cookie = password_login(&app, email, "old-password").await.unwrap();
    let response = send(
        &app,
        post("/auth/password", Some(&password_cookie), body.clone()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let message = body_json(response).await["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(message.contains("sign in with Google"), "{message}");

    // Neither attempt changed anything.
    assert!(password_login(&app, email, "new-password").await.is_none());
    assert_eq!(
        status(&app, get("/api/sessions", Some(&password_cookie))).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn google_session_sets_its_own_password_and_signs_out_other_sessions() {
    let (app, state, _db) = server(with_google).await;
    let email = "dev@example.com";
    // Someone already put a password on the account and is signed in with it.
    seed_password(&state, email, "intruder-password").await;
    let intruder = password_login(&app, email, "intruder-password")
        .await
        .unwrap();
    let other_browser = google_session(&state, email).await;
    let caller = google_session(&state, email).await;
    state
        .repo
        .upsert_user("bystander@example.com", None)
        .await
        .unwrap();
    for cookie in [&intruder, &other_browser, &caller] {
        assert_eq!(
            status(&app, get("/api/sessions", Some(cookie))).await,
            StatusCode::OK
        );
    }

    // The same minimum length as registration.
    let response = send(
        &app,
        post(
            "/auth/password",
            Some(&caller),
            json!({ "password": "short" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // The account is the session's own: an email in the body is not used.
    let response = send(
        &app,
        post(
            "/auth/password",
            Some(&caller),
            json!({ "email": "bystander@example.com", "password": "owner-password" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(password_hash(&state, "bystander@example.com").await, None);

    // The new password logs in and the old one does not.
    assert!(password_login(&app, email, "owner-password")
        .await
        .is_some());
    assert!(password_login(&app, email, "intruder-password")
        .await
        .is_none());

    // Every session that existed before is signed out, also for this route.
    for cookie in [&intruder, &other_browser] {
        assert_eq!(
            status(&app, get("/api/sessions", Some(cookie))).await,
            StatusCode::UNAUTHORIZED
        );
    }
    let response = send(
        &app,
        post(
            "/auth/password",
            Some(&other_browser),
            json!({ "password": "another-password" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(password_login(&app, email, "another-password")
        .await
        .is_none());

    // The caller stays signed in, still as a Google session.
    assert_eq!(
        status(&app, get("/api/sessions", Some(&caller))).await,
        StatusCode::OK
    );
    let config = auth_config(&app, Some(&caller)).await;
    assert_eq!(config["user"]["email"], json!(email));
    assert_eq!(config["user"]["can_set_password"], json!(true));
    let response = send(
        &app,
        post(
            "/auth/password",
            Some(&caller),
            json!({ "password": "changed-again" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(password_login(&app, email, "changed-again").await.is_some());
}

#[tokio::test]
async fn google_session_of_an_administrator_can_set_a_password() {
    let (app, state, _db) = server(with_google).await;
    let cookie = google_session(&state, ADMIN).await;
    let response = send(
        &app,
        post(
            "/auth/password",
            Some(&cookie),
            json!({ "password": "admin-password" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(password_login(&app, ADMIN, "admin-password")
        .await
        .is_some());
}

#[tokio::test]
async fn signing_in_with_a_password_replaces_the_google_marker() {
    let (app, state, _db) = server(with_google).await;
    let email = "dev@example.com";
    seed_password(&state, email, "known-password").await;
    let cookie = google_session(&state, email).await;

    // The same browser session now proves only the password.
    let response = send(
        &app,
        post(
            "/auth/login",
            Some(&cookie),
            json!({ "email": email, "password": "known-password" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let config = auth_config(&app, Some(&cookie)).await;
    assert_eq!(config["user"]["email"], json!(email));
    assert_eq!(config["user"]["can_set_password"], json!(false));
    assert_eq!(
        status(
            &app,
            post(
                "/auth/password",
                Some(&cookie),
                json!({ "password": "new-password" })
            )
        )
        .await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn password_only_server_keeps_open_registration() {
    let (app, state, _db) = server(|_| {}).await;
    let config = auth_config(&app, None).await;
    assert_eq!(config["google_enabled"], json!(false));
    assert_eq!(config["registration_enabled"], json!(true));

    state
        .repo
        .upsert_user("shared-with@example.com", None)
        .await
        .unwrap();
    for email in ["new@example.com", "shared-with@example.com"] {
        let response = send(
            &app,
            post(
                "/auth/register",
                None,
                json!({ "email": email, "password": "chosen-password" }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED, "{email}");
        let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().to_string();
        assert_eq!(
            status(&app, get("/api/sessions", Some(&cookie))).await,
            StatusCode::OK
        );

        // Without Google there is no set-password route or affordance.
        let config = auth_config(&app, Some(&cookie)).await;
        assert_eq!(config["user"]["email"], json!(email));
        assert_eq!(config["user"]["can_set_password"], json!(false));
        assert_eq!(
            status(
                &app,
                post(
                    "/auth/password",
                    Some(&cookie),
                    json!({ "password": "another-password" })
                )
            )
            .await,
            StatusCode::NOT_FOUND
        );
        assert!(password_login(&app, email, "chosen-password")
            .await
            .is_some());
    }
}

#[tokio::test]
async fn auth_config_reports_registration_and_set_password_per_setup() {
    // Google and passwords: no open registration; only a Google session may
    // set a password.
    let (app, state, _db) = server(with_google).await;
    let email = "dev@example.com";
    seed_password(&state, email, "known-password").await;
    let config = auth_config(&app, None).await;
    assert_eq!(config["google_enabled"], json!(true));
    assert_eq!(config["password_enabled"], json!(true));
    assert_eq!(config["signup_verification_enabled"], json!(false));
    assert_eq!(config["registration_enabled"], json!(false));
    assert_eq!(config["user"], Value::Null);

    let google = google_session(&state, email).await;
    let config = auth_config(&app, Some(&google)).await;
    assert_eq!(config["registration_enabled"], json!(false));
    assert_eq!(config["user"]["email"], json!(email));
    assert_eq!(config["user"]["can_set_password"], json!(true));

    let password = password_login(&app, email, "known-password").await.unwrap();
    let config = auth_config(&app, Some(&password)).await;
    assert_eq!(config["user"]["email"], json!(email));
    assert_eq!(config["user"]["can_set_password"], json!(false));

    // Google without passwords: nothing to register or set.
    let (app, state, _db) = server(|config| {
        with_google(config);
        config.password_auth_enabled = false;
    })
    .await;
    let google = google_session(&state, email).await;
    let config = auth_config(&app, Some(&google)).await;
    assert_eq!(config["registration_enabled"], json!(false));
    assert_eq!(config["user"]["can_set_password"], json!(false));
    for path in ["/auth/password", "/auth/register"] {
        assert_eq!(
            status(
                &app,
                post(
                    path,
                    Some(&google),
                    json!({ "email": email, "password": "new-password" })
                )
            )
            .await,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }

    // Email-verified signup replaces open registration.
    let (app, _state, _db) = server(|config| {
        config.signup_email = SignupEmailConfig {
            smtp_url: Some("smtps://sender:password@localhost".into()),
            from: Some("sender@example.com".into()),
            public_url: Some("https://example.com".into()),
        };
    })
    .await;
    let config = auth_config(&app, None).await;
    assert_eq!(config["signup_verification_enabled"], json!(true));
    assert_eq!(config["registration_enabled"], json!(false));
}

/// The store replaces the password and moves the authentication version in one
/// step, and only from the version the caller holds.
async fn exercise_replace_password(repo: Arc<dyn conversations_server::Repository>) {
    let email = "dev@example.com";
    assert_eq!(repo.replace_password(email, "h1", 0).await.unwrap(), None);
    repo.upsert_user(email, None).await.unwrap();
    repo.upsert_user("other@example.com", None).await.unwrap();
    let start = repo.get_user_auth_version(email).await.unwrap().unwrap();

    let next = repo.replace_password(email, "h1", start).await.unwrap();
    assert_eq!(next, Some(start + 1));
    assert_eq!(repo.get_user_auth_version(email).await.unwrap(), next);

    // The version already moved: nothing is written.
    assert_eq!(
        repo.replace_password(email, "h2", start).await.unwrap(),
        None
    );
    let (_, hash) = repo.get_user_with_password(email).await.unwrap().unwrap();
    assert_eq!(hash.as_deref(), Some("h1"));
    assert_eq!(repo.get_user_auth_version(email).await.unwrap(), next);

    let (_, other) = repo
        .get_user_with_password("other@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other, None);
    assert_eq!(
        repo.get_user_auth_version("other@example.com")
            .await
            .unwrap(),
        Some(start)
    );
}

#[tokio::test]
async fn replace_password_is_versioned_sqlite() {
    let (_app, state, _db) = server(|_| {}).await;
    exercise_replace_password(state.repo.clone()).await;
}

#[tokio::test]
#[ignore = "requires a disposable empty Postgres database in PUBLICATION_TEST_DATABASE_URL"]
async fn replace_password_is_versioned_postgres() {
    let url = std::env::var("PUBLICATION_TEST_DATABASE_URL").unwrap();
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("replace_password_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let url = format!("{url}?options=-csearch_path%3D{schema}");
    let repo = conversations_server::store::PostgresRepo::connect(&url)
        .await
        .unwrap();
    exercise_replace_password(Arc::new(repo.clone())).await;
    repo.pool().close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}
