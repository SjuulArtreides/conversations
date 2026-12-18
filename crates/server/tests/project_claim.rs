//! `POST /api/projects` with a host-signed claim, auth ON so owner binding is
//! real: the project keeps the host's id, links that host, and the id can never
//! be taken again once used or deleted.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use conversations_core::project_share::{
    claim_signed_message, ProjectClaim, ProjectClaimOp, PROJECT_CLAIM_VERSION,
};
use conversations_server::{build_router_with_auth, AppState, Config, SqliteRepo};
use http_body_util::BodyExt;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
use sqlx::{Connection, SqliteConnection};
use tower::ServiceExt;

struct Host {
    pair: Ed25519KeyPair,
}

impl Host {
    fn new() -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Self {
            pair: Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap(),
        }
    }

    fn key(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    fn host_id(&self) -> String {
        B64.encode(ring::digest::digest(&ring::digest::SHA256, &self.key()).as_ref())
    }

    fn sign(&self, op: &ProjectClaimOp, domain_message: impl Fn(&[u8]) -> Vec<u8>) -> ProjectClaim {
        let bytes = serde_json::to_vec(op).unwrap();
        let sig = self.pair.sign(&domain_message(&bytes));
        ProjectClaim {
            host_key: B64.encode(self.key()),
            op: B64.encode(&bytes),
            sig: B64.encode(sig.as_ref()),
        }
    }

    fn claim(&self, owner: &str, project: &str) -> ProjectClaim {
        self.sign(&self.op(owner, project), claim_signed_message)
    }

    fn op(&self, owner: &str, project: &str) -> ProjectClaimOp {
        let now = now();
        ProjectClaimOp {
            v: PROJECT_CLAIM_VERSION,
            host: self.host_id(),
            owner: owner.into(),
            project: project.into(),
            iat: now,
            exp: now + 300,
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

struct TempDb(std::path::PathBuf);
impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}-wal", self.0.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.0.display()));
    }
}

async fn app() -> (axum::Router, TempDb, String, String) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("conv-claim-{nanos}-{n}.sqlite"));
    let repo = SqliteRepo::connect(&format!("sqlite://{}?mode=rwc", path.display()))
        .await
        .unwrap();
    let config = Config {
        auth_enabled: true,
        password_auth_enabled: true,
        ..Config::default()
    };
    let app = build_router_with_auth(AppState::new(Arc::new(repo), Arc::new(config)))
        .await
        .unwrap();
    let register = |email: &str| {
        Request::builder()
            .method("POST")
            .uri("/auth/register")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({"email": email, "password": "hunter2pass"})).unwrap(),
            ))
            .unwrap()
    };
    let cookie = |resp: axum::response::Response| {
        resp.headers()
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    };
    let alice = cookie(
        app.clone()
            .oneshot(register("alice@example.com"))
            .await
            .unwrap(),
    );
    let bob = cookie(
        app.clone()
            .oneshot(register("bob@example.com"))
            .await
            .unwrap(),
    );
    (app, TempDb(path), alice, bob)
}

async fn send(
    app: &axum::Router,
    cookie: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", cookie);
    let body = match body {
        Some(body) => {
            req = req.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&body).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn create_body(claim: &ProjectClaim) -> Value {
    json!({"name": "Shared one", "claim": claim, "host_label": "Work laptop"})
}

const ID: &str = "aaaaaaaa-2222-4333-8444-bbbbbbbbbbbb";

#[tokio::test]
async fn valid_claim_creates_project_with_that_id_and_links_the_host() {
    let (app, _db, alice, _bob) = app().await;
    let host = Host::new();
    let (status, project) = send(
        &app,
        &alice,
        "POST",
        "/api/projects/share-claim",
        Some(create_body(&host.claim("alice@example.com", ID))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    assert_eq!(project["id"], ID);
    assert_eq!(project["visibility"], "restricted");

    let (status, detail) = send(&app, &alice, "GET", &format!("/api/projects/{ID}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let hosts = detail["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1, "{detail}");
    assert_eq!(hosts[0]["host_id"], host.host_id());
    assert_eq!(hosts[0]["label"], "Work laptop");
    assert_eq!(hosts[0]["owner_email"], "alice@example.com");
    assert_eq!(
        hosts[0]["host_descriptor"],
        format!("chd1.{}", B64.encode(host.key()))
    );
    assert!(detail["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["email"] == "alice@example.com" && m["role"] == "owner"));
}

#[tokio::test]
async fn bad_claims_are_refused_and_create_nothing() {
    let (app, _db, alice, bob) = app().await;
    let host = Host::new();
    let post = |cookie: &str, claim: ProjectClaim| {
        let app = app.clone();
        let cookie = cookie.to_string();
        async move {
            send(
                &app,
                &cookie,
                "POST",
                "/api/projects/share-claim",
                Some(create_body(&claim)),
            )
            .await
            .0
        }
    };

    // Signed under another domain (a publication signature).
    let other_domain = host.sign(&host.op("alice@example.com", ID), |b| {
        conversations_core::publication::signed_message(b)
    });
    assert_eq!(post(&alice, other_domain).await, StatusCode::FORBIDDEN);

    // Tampered payload with the old signature.
    let mut tampered = host.claim("alice@example.com", ID);
    let mut op: ProjectClaimOp =
        serde_json::from_slice(&B64.decode(&tampered.op).unwrap()).unwrap();
    op.project = "99999999-2222-4333-8444-555555555555".into();
    tampered.op = B64.encode(serde_json::to_vec(&op).unwrap());
    assert_eq!(post(&alice, tampered).await, StatusCode::FORBIDDEN);

    // Host field names a different host than the key.
    let mut op = host.op("alice@example.com", ID);
    op.host = Host::new().host_id();
    assert_eq!(
        post(&alice, host.sign(&op, claim_signed_message)).await,
        StatusCode::FORBIDDEN
    );

    // A claim issued for alice cannot be used by bob.
    assert_eq!(
        post(&bob, host.claim("alice@example.com", ID)).await,
        StatusCode::FORBIDDEN
    );

    // Expired.
    let mut op = host.op("alice@example.com", ID);
    op.iat = now() - 400;
    op.exp = now() - 100;
    let status = post(&alice, host.sign(&op, claim_signed_message)).await;
    assert!(status.is_client_error(), "{status}");

    // Lifetime longer than the server allows.
    let mut op = host.op("alice@example.com", ID);
    op.exp = op.iat + 601;
    assert_eq!(
        post(&alice, host.sign(&op, claim_signed_message)).await,
        StatusCode::BAD_REQUEST
    );

    // Issued in the future.
    let mut op = host.op("alice@example.com", ID);
    op.iat = now() + 3600;
    op.exp = op.iat + 300;
    assert_eq!(
        post(&alice, host.sign(&op, claim_signed_message)).await,
        StatusCode::BAD_REQUEST
    );

    // Non-canonical ids.
    for bad in [ID.to_uppercase(), ID.replace('-', ""), "not-a-uuid".into()] {
        assert_eq!(
            post(&alice, host.claim("alice@example.com", &bad)).await,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    let (status, _) = send(&app, &alice, "GET", &format!("/api/projects/{ID}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_existing_or_deleted_id_cannot_be_claimed() {
    let (app, db, alice, bob) = app().await;
    let host = Host::new();
    let body = create_body(&host.claim("alice@example.com", ID));
    let (status, _) = send(
        &app,
        &alice,
        "POST",
        "/api/projects/share-claim",
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Same id again, even by the same account.
    let (status, err) = send(
        &app,
        &alice,
        "POST",
        "/api/projects/share-claim",
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(err.to_string().contains("already been shared"), "{err}");

    // Another account with its own valid claim for the same id.
    let other_host = Host::new();
    let (status, _) = send(
        &app,
        &bob,
        "POST",
        "/api/projects/share-claim",
        Some(create_body(&other_host.claim("bob@example.com", ID))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Deletion must wait for a concurrent SQLite writer before checking the owner.
    let mut writer = SqliteConnection::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let mut transaction = writer.begin().await.unwrap();
    sqlx::query("UPDATE projects SET updated_at = updated_at WHERE id = ?")
        .bind(ID)
        .execute(&mut *transaction)
        .await
        .unwrap();

    let uri = format!("/api/projects/{ID}");
    let delete = send(&app, &alice, "DELETE", &uri, None);
    tokio::pin!(delete);
    let early = tokio::time::timeout(std::time::Duration::from_millis(150), &mut delete).await;
    transaction.commit().await.unwrap();
    let (status, error) = match early {
        Ok(response) => response,
        Err(_) => delete.await,
    };
    assert_eq!(status, StatusCode::NO_CONTENT, "{error}");

    // After deletion the id stays taken.
    for (cookie, email, h) in [
        (&alice, "alice@example.com", &host),
        (&bob, "bob@example.com", &other_host),
    ] {
        let (status, _) = send(
            &app,
            cookie,
            "POST",
            "/api/projects/share-claim",
            Some(create_body(&h.claim(email, ID))),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    let (status, _) = send(&app, &alice, "GET", &format!("/api/projects/{ID}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn create_without_a_claim_is_unchanged() {
    let (app, _db, alice, _bob) = app().await;
    let (status, project) = send(
        &app,
        &alice,
        "POST",
        "/api/projects",
        Some(json!({"name": "Plain"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = project["id"].as_str().unwrap();
    assert_ne!(id, ID);
    assert_eq!(project["host_count"], 0);
    // A project deleted without a claim also never comes back.
    let (status, _) = send(&app, &alice, "DELETE", &format!("/api/projects/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let host = Host::new();
    let (status, _) = send(
        &app,
        &alice,
        "POST",
        "/api/projects/share-claim",
        Some(create_body(&host.claim("alice@example.com", id))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn host_label_is_counted_in_characters() {
    let (app, _db, alice, _bob) = app().await;
    let host = Host::new();
    let claim = host.claim("alice@example.com", ID);
    // 64 two-byte characters: 128 bytes, still within the limit.
    let ok = "é".repeat(64);
    let (status, _) = send(
        &app,
        &alice,
        "POST",
        "/api/projects/share-claim",
        Some(json!({"name": "P", "claim": claim, "host_label": ok.clone()})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, detail) = send(&app, &alice, "GET", &format!("/api/projects/{ID}"), None).await;
    assert_eq!(detail["hosts"][0]["label"], ok);

    let host = Host::new();
    let other = "aaaaaaaa-2222-4333-8444-cccccccccccc";
    let (status, _) = send(
        &app,
        &alice,
        "POST",
        "/api/projects/share-claim",
        Some(json!({
            "name": "P",
            "claim": host.claim("alice@example.com", other),
            "host_label": "é".repeat(65)
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_plain_create_route_ignores_a_claim_and_never_uses_its_id() {
    // An older server has no share-claim route and would take this path; it
    // must create an unrelated project, which is why the client uses the
    // dedicated route and treats 404/405 as "server too old".
    let (app, _db, alice, _bob) = app().await;
    let host = Host::new();
    let (status, project) = send(
        &app,
        &alice,
        "POST",
        "/api/projects",
        Some(create_body(&host.claim("alice@example.com", ID))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(project["id"], ID);
    assert_eq!(project["host_count"], 0);
}
