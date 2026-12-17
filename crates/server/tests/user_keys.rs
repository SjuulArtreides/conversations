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
    let impostor = ed25519();
    let _c = attach(&impostor, card(&impostor, &id_of(&host_a), &forged));
    publish(&forged).await;
    let all = sorted(vec![
        id_of(&second),
        id_of(&other),
        id_of(&loose),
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
        id_of(&forged),
        id_of(&shared),
        id_of(&first),
        id_of(&next),
    ]);
    assert_eq!(listed().await, all);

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
        sorted(vec![
            id_of(&second),
            id_of(&other),
            id_of(&forged),
            id_of(&shared),
            id_of(&first),
            id_of(&next)
        ])
    );

    task.abort();
}
