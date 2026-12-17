//! Account-bound key publication and directory discovery over HTTP.
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use conversations_server::{build_router, AppState, Config, Repository, SqliteRepo};
use ring::signature::{EcdsaKeyPair, Ed25519KeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::{json, Value};
use std::sync::Arc;

#[tokio::test]
async fn publication_requires_possession_owner_and_fresh_challenge() {
    let repo = SqliteRepo::connect("sqlite::memory:").await.unwrap();
    repo.upsert_user("alice@example.com", Some("Alice"))
        .await
        .unwrap();
    repo.upsert_user("bob@example.com", Some("Bob"))
        .await
        .unwrap();
    let pool = repo.pool().clone();
    let state = AppState::new(
        Arc::new(repo),
        Arc::new(Config {
            auth_enabled: false,
            ..Config::default()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task =
        tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let http = reqwest::Client::new();
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let public = STANDARD.encode(pair.public_key().as_ref());
    let begin = || {
        http.post(format!("{base}/api/user-keys/challenge"))
            .header("x-demo-user", "alice@example.com")
            .json(&json!({"public_key":public,"label":"Browser"}))
    };
    let publish = |owner: &str, proof: &Value| {
        http.post(format!("{base}/api/user-keys"))
            .header("x-demo-user", owner)
            .json(proof)
    };
    let challenge: Value = begin()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bytes = format!(
        "conversations-browser-key/v1\n{}",
        challenge["payload"].as_str().unwrap()
    );
    let sig = URL_SAFE_NO_PAD.encode(pair.sign(&rng, bytes.as_bytes()).unwrap().as_ref());
    let proof = json!({"challenge":challenge["challenge"],"signature":sig});
    assert_eq!(
        http.get(format!("{base}/api/user-keys"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        publish("bob@example.com", &proof)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let tampered =
        json!({"challenge":challenge["challenge"],"signature":URL_SAFE_NO_PAD.encode([0u8;64])});
    assert_eq!(
        publish("alice@example.com", &tampered)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let other_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let other =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, other_pkcs8.as_ref(), &rng)
            .unwrap();
    let wrong_key = json!({"challenge":challenge["challenge"],"signature":URL_SAFE_NO_PAD.encode(other.sign(&rng, bytes.as_bytes()).unwrap().as_ref())});
    assert_eq!(
        publish("alice@example.com", &wrong_key)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    for changed in [
        bytes.replace("publish_browser_key", "another_purpose"),
        bytes.replace("alice@example.com", "bob@example.com"),
    ] {
        let changed_proof = json!({"challenge":challenge["challenge"],"signature":URL_SAFE_NO_PAD.encode(pair.sign(&rng, changed.as_bytes()).unwrap().as_ref())});
        assert_eq!(
            publish("alice@example.com", &changed_proof)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    let (first, duplicate) = tokio::join!(
        publish("alice@example.com", &proof).send(),
        publish("alice@example.com", &proof).send()
    );
    let mut statuses = [
        first.unwrap().status().as_u16(),
        duplicate.unwrap().status().as_u16(),
    ];
    statuses.sort();
    assert_eq!(statuses, [200, 400]);
    assert_eq!(
        publish("alice@example.com", &proof)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let directory: Value = http
        .get(format!("{base}/api/user-keys?q=Alice"))
        .header("x-demo-user", "bob@example.com")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(directory["users"].as_array().unwrap().len(), 1);
    assert_eq!(directory["users"][0]["keys"][0]["public_key"], public);
    assert_eq!(directory["users"][0]["keys"][0]["alg"], "es256");
    let expired: Value = begin().send().await.unwrap().json().await.unwrap();
    sqlx::query("UPDATE browser_key_challenges SET expires_at = 0")
        .execute(&pool)
        .await
        .unwrap();
    let bytes = format!(
        "conversations-browser-key/v1\n{}",
        expired["payload"].as_str().unwrap()
    );
    let signature = URL_SAFE_NO_PAD.encode(pair.sign(&rng, bytes.as_bytes()).unwrap().as_ref());
    assert_eq!(
        publish(
            "alice@example.com",
            &json!({"challenge":expired["challenge"],"signature":signature})
        )
        .send()
        .await
        .unwrap()
        .status(),
        400
    );

    // Ed25519 machine agent key publication works alongside ES256 browser keys,
    // and concurrent challenges for the same user do not clobber each other.
    let ed_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let ed_pair = Ed25519KeyPair::from_pkcs8(ed_pkcs8.as_ref()).unwrap();
    let ed_public = STANDARD.encode(ed_pair.public_key().as_ref());

    // Wrong key length for ed25519 is rejected.
    assert_eq!(
        http.post(format!("{base}/api/user-keys/challenge"))
            .header("x-demo-user", "alice@example.com")
            .json(&json!({"public_key": public, "label": "Mac (agent)", "alg": "ed25519"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Start two challenges concurrently (e.g. browser + host daemon).
    let c_es256: Value = begin().send().await.unwrap().json().await.unwrap();
    let c_ed25519: Value = http
        .post(format!("{base}/api/user-keys/challenge"))
        .header("x-demo-user", "alice@example.com")
        .json(&json!({"public_key": ed_public, "label": "Alice MacBook (agent)", "alg": "ed25519"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(c_ed25519["payload"]
        .as_str()
        .unwrap()
        .contains("publish_agent_key"));

    let ed_bytes = format!(
        "conversations-browser-key/v1\n{}",
        c_ed25519["payload"].as_str().unwrap()
    );
    let ed_sig = URL_SAFE_NO_PAD.encode(ed_pair.sign(ed_bytes.as_bytes()).as_ref());
    assert_eq!(
        publish(
            "alice@example.com",
            &json!({"challenge": c_ed25519["challenge"], "signature": ed_sig})
        )
        .send()
        .await
        .unwrap()
        .status(),
        200
    );
    // Earlier concurrent ES256 challenge is still valid.
    let es_bytes = format!(
        "conversations-browser-key/v1\n{}",
        c_es256["payload"].as_str().unwrap()
    );
    let es_sig = URL_SAFE_NO_PAD.encode(pair.sign(&rng, es_bytes.as_bytes()).unwrap().as_ref());
    assert_eq!(
        publish(
            "alice@example.com",
            &json!({"challenge": c_es256["challenge"], "signature": es_sig})
        )
        .send()
        .await
        .unwrap()
        .status(),
        200
    );

    let dir_after: Value = http
        .get(format!("{base}/api/user-keys?q=Alice"))
        .header("x-demo-user", "bob@example.com")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let keys = dir_after["users"][0]["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    assert!(keys
        .iter()
        .any(|k| k["alg"] == "ed25519" && k["public_key"] == ed_public));
    assert!(keys
        .iter()
        .any(|k| k["alg"] == "es256" && k["public_key"] == public));

    task.abort();
}

/// A signed machine card for `host` naming `agent` as its agent key.
fn card(
    host: &Ed25519KeyPair,
    host_id: &str,
    agent: &Ed25519KeyPair,
) -> conversations_core::host_relay::Signed {
    let payload = serde_json::to_vec(&conversations_core::host_relay::MachineCard {
        v: 1,
        typ: "machine_card".into(),
        host: host_id.into(),
        agent_key: URL_SAFE_NO_PAD.encode(agent.public_key().as_ref()),
        label: "Mac".into(),
    })
    .unwrap();
    let mut message = conversations_core::host_relay::HOST_DOMAIN.to_vec();
    message.extend_from_slice(&payload);
    conversations_core::host_relay::Signed {
        p: URL_SAFE_NO_PAD.encode(&payload),
        s: URL_SAFE_NO_PAD.encode(host.sign(&message).as_ref()),
    }
}

async fn publish_agent(http: &reqwest::Client, base: &str, agent: &Ed25519KeyPair) {
    let public = STANDARD.encode(agent.public_key().as_ref());
    let challenge: Value = http
        .post(format!("{base}/api/user-keys/challenge"))
        .header("x-demo-user", "alice@example.com")
        .json(&json!({"public_key": public, "label": "Mac (agent)", "alg": "ed25519"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let payload = challenge["payload"].as_str().unwrap();
    let signature = URL_SAFE_NO_PAD.encode(
        agent
            .sign(format!("conversations-browser-key/v1\n{payload}").as_bytes())
            .as_ref(),
    );
    let status = http
        .post(format!("{base}/api/user-keys"))
        .header("x-demo-user", "alice@example.com")
        .json(&json!({"challenge": challenge["challenge"], "signature": signature}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 200);
}

fn ed25519() -> Ed25519KeyPair {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
}

fn id_of(key: &Ed25519KeyPair) -> String {
    URL_SAFE_NO_PAD.encode(ring::digest::digest(
        &ring::digest::SHA256,
        key.public_key().as_ref(),
    ))
}

#[tokio::test]
async fn an_agent_key_replaces_older_keys_from_its_host_and_owners_can_remove_keys() {
    let repo = SqliteRepo::connect("sqlite::memory:").await.unwrap();
    for (email, name) in [("alice@example.com", "Alice"), ("bob@example.com", "Bob")] {
        repo.upsert_user(email, Some(name)).await.unwrap();
    }
    let state = AppState::new(
        Arc::new(repo),
        Arc::new(Config {
            auth_enabled: false,
            ..Config::default()
        }),
    );
    let relay = state.host_relay.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task =
        tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let http = reqwest::Client::new();
    let publish = |agent| publish_agent(&http, &base, agent);
    let listed = || {
        let (http, base) = (http.clone(), base.clone());
        async move {
            let directory: Value = http
                .get(format!("{base}/api/user-keys?q=Alice"))
                .header("x-demo-user", "bob@example.com")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let mut kids: Vec<String> = directory["users"][0]["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| k["kid"].as_str().unwrap().to_owned())
                .collect();
            kids.sort();
            kids
        }
    };
    let sorted = |mut kids: Vec<String>| {
        kids.sort();
        kids
    };
    let attach = |host: &Ed25519KeyPair, card| {
        relay
            .attach(
                "alice@example.com",
                &id_of(host),
                &URL_SAFE_NO_PAD.encode(host.public_key().as_ref()),
                Some(card),
            )
            .unwrap()
    };

    // A host's new agent key replaces the one it published before.
    let (host_a, host_b) = (ed25519(), ed25519());
    let (first, second) = (ed25519(), ed25519());
    let _a = attach(&host_a, card(&host_a, &id_of(&host_a), &first));
    publish(&first).await;
    assert_eq!(listed().await, vec![id_of(&first)]);
    let _a = attach(&host_a, card(&host_a, &id_of(&host_a), &second));
    publish(&second).await;
    assert_eq!(listed().await, vec![id_of(&second)]);

    // Another host's key is kept.
    let other = ed25519();
    let _b = attach(&host_b, card(&host_b, &id_of(&host_b), &other));
    publish(&other).await;
    assert_eq!(listed().await, sorted(vec![id_of(&second), id_of(&other)]));

    // A card that does not carry the key, or claims another host, ties it to
    // no host, so nothing is replaced.
    let (loose, forged) = (ed25519(), ed25519());
    publish(&loose).await;
    let (impostor, impostor_key) = (ed25519(), ed25519());
    let _c = attach(&impostor, card(&impostor, &id_of(&impostor), &impostor_key));
    publish(&impostor_key).await;
    let _c = attach(&impostor, card(&impostor, &id_of(&host_a), &forged));
    publish(&forged).await;
    let all = sorted(vec![
        id_of(&second),
        id_of(&other),
        id_of(&loose),
        id_of(&impostor_key),
        id_of(&forged),
    ]);
    assert_eq!(listed().await, all);

    // Two hosts whose cards both name a key tie it to neither.
    drop((_b, _c));
    let (host_d, host_e, shared) = (ed25519(), ed25519(), ed25519());
    let _d = attach(&host_d, card(&host_d, &id_of(&host_d), &shared));
    let _e = attach(&host_e, card(&host_e, &id_of(&host_e), &shared));
    publish(&shared).await;
    let next = ed25519();
    let _d = attach(&host_d, card(&host_d, &id_of(&host_d), &first));
    publish(&first).await;
    let _e = attach(&host_e, card(&host_e, &id_of(&host_e), &next));
    publish(&next).await;
    let all = sorted(vec![
        id_of(&second),
        id_of(&other),
        id_of(&loose),
        id_of(&impostor_key),
        id_of(&forged),
        id_of(&shared),
        id_of(&first),
        id_of(&next),
    ]);
    assert_eq!(listed().await, all);

    // A key tied to one host is never moved to another that names it later,
    // so that host's older keys stay.
    drop((_d, _e));
    let (host_f, f_key) = (ed25519(), ed25519());
    let _f = attach(&host_f, card(&host_f, &id_of(&host_f), &f_key));
    publish(&f_key).await;
    let _f = attach(&host_f, card(&host_f, &id_of(&host_f), &other));
    publish(&other).await;
    // When host F then publishes a newer key, only F's own older key goes.
    let f_next = ed25519();
    let _f = attach(&host_f, card(&host_f, &id_of(&host_f), &f_next));
    publish(&f_next).await;
    let all = sorted([all, vec![id_of(&f_next)]].concat());
    assert_eq!(listed().await, all);
    drop(_f);

    // Only the owner can remove a key; an unknown key looks the same.
    let remove = |owner: &str, kid: String| {
        http.delete(format!("{base}/api/user-keys/{kid}"))
            .header("x-demo-user", owner)
            .send()
    };
    assert_eq!(
        remove("bob@example.com", id_of(&loose))
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        remove("alice@example.com", id_of(&ed25519()))
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(listed().await, all);
    assert_eq!(
        remove("alice@example.com", id_of(&loose))
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        listed().await,
        all.iter()
            .filter(|kid| **kid != id_of(&loose))
            .cloned()
            .collect::<Vec<_>>()
    );

    task.abort();
}

#[tokio::test]
async fn a_late_publish_never_removes_a_newer_key_of_its_host() {
    use conversations_server::user_keys::{BrowserKey, Challenge};
    let repo = SqliteRepo::connect("sqlite::memory:").await.unwrap();
    repo.upsert_user("alice@example.com", None).await.unwrap();
    let now = chrono::Utc::now();
    let publish = |name: &str, minutes: i64| {
        let (repo, name) = (&repo, name.to_owned());
        async move {
            let c = Challenge {
                challenge: name.clone(),
                user_email: "alice@example.com".into(),
                payload: name.clone(),
                expires_at: now.timestamp() + 300,
            };
            repo.save_browser_key_challenge(&c).await.unwrap();
            let key = BrowserKey {
                kid: name.clone(),
                alg: "ed25519".into(),
                public_key: name,
                label: "Mac (agent)".into(),
                created_at: now + chrono::Duration::minutes(minutes),
                linked: false,
            };
            repo.publish_browser_key(&c, &key, Some("host"), now.timestamp())
                .await
                .unwrap()
        }
    };
    let kids = || async {
        let mut kids: Vec<String> = repo
            .browser_keys("alice@example.com")
            .await
            .unwrap()
            .into_iter()
            .map(|k| k.kid)
            .collect();
        kids.sort();
        kids
    };
    assert_eq!(publish("newer", 2).await, Some(true));
    // The older key's publish finishes last: it must not remove the newer one.
    assert_eq!(publish("older", 1).await, Some(true));
    assert_eq!(kids().await, vec!["newer".to_owned(), "older".to_owned()]);
    // Publishing it again keeps its first date, so it still removes nothing.
    assert_eq!(publish("older", 5).await, Some(true));
    assert_eq!(kids().await, vec!["newer".to_owned(), "older".to_owned()]);
    assert_eq!(publish("newest", 3).await, Some(true));
    assert_eq!(kids().await, vec!["newest".to_owned()]);
    assert!(repo
        .browser_keys("alice@example.com")
        .await
        .unwrap()
        .iter()
        .all(|k| k.linked));
}

/// Attach `host` like a real host does, presenting a card for `agent`. Returns
/// the `agent_key_published` flag of the first event, and the open stream so
/// the host stays connected.
async fn connect_host(
    http: &reqwest::Client,
    base: &str,
    host: &Ed25519KeyPair,
    agent: &Ed25519KeyPair,
) -> (Value, impl futures::Stream) {
    use futures::StreamExt;
    let id = id_of(host);
    let signed = card(host, &id, agent);
    let public = URL_SAFE_NO_PAD.encode(host.public_key().as_ref());
    let nonce: Value = http
        .post(format!("{base}/api/host-relay/{id}/challenge"))
        .header("x-demo-user", "alice@example.com")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let nonce = nonce["nonce"].as_str().unwrap();
    let sig = URL_SAFE_NO_PAD.encode(
        host.sign(&conversations_core::host_relay::attach_message(&id, nonce))
            .as_ref(),
    );
    let response = http
        .get(format!(
            "{base}/api/host-relay/{id}/stream?nonce={nonce}&pub={public}&sig={sig}&card_p={}&card_s={}",
            signed.p, signed.s
        ))
        .header("x-demo-user", "alice@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut events = response.bytes_stream();
    let mut buffer = String::new();
    loop {
        buffer.push_str(&String::from_utf8_lossy(
            &events.next().await.unwrap().unwrap(),
        ));
        if let Some(line) = buffer.lines().find_map(|l| l.strip_prefix("data:")) {
            let first: Value = serde_json::from_str(line.trim()).unwrap();
            return (first["agent_key_published"].clone(), events);
        }
    }
}

#[tokio::test]
async fn the_relay_tells_a_host_whether_its_agent_key_is_listed() {
    let repo = SqliteRepo::connect("sqlite::memory:").await.unwrap();
    repo.upsert_user("alice@example.com", Some("Alice"))
        .await
        .unwrap();
    let state = AppState::new(
        Arc::new(repo),
        Arc::new(Config {
            auth_enabled: false,
            ..Config::default()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task =
        tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let http = reqwest::Client::new();
    let host = ed25519();
    let connect = |agent| connect_host(&http, &base, &host, agent);
    let (key, next) = (ed25519(), ed25519());
    // Published while no host names it: listed but not tied, so publish again.
    publish_agent(&http, &base, &key).await;
    let (flag, _stream) = connect(&key).await;
    assert_eq!(flag, false);
    publish_agent(&http, &base, &key).await;
    let (flag, _stream) = connect(&key).await;
    assert_eq!(flag, true);
    // Another host naming the same key is told it is listed, so it does not
    // publish on every reconnect.
    let (flag, _other) = connect_host(&http, &base, &ed25519(), &key).await;
    assert_eq!(flag, true);
    let (flag, _stream) = connect(&next).await;
    assert_eq!(flag, false);
    // Once removed, the host is told to publish its key again.
    let removed = http
        .delete(format!("{base}/api/user-keys/{}", id_of(&key)))
        .header("x-demo-user", "alice@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 204);
    let (flag, _stream) = connect(&key).await;
    assert_eq!(flag, false);
    task.abort();
}
