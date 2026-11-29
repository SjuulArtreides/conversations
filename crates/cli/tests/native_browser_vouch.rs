#![cfg(unix)]

#[path = "support/native_hosts.rs"]
#[allow(dead_code)]
mod native;
#[path = "support/private_rtc.rs"]
#[allow(dead_code)]
mod rtc;

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use native::{start_central, wait_until, NativeHost};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::json;

struct Browser {
    public_key: String,
    kid: String,
}

impl Browser {
    fn new() -> Self {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = pair.public_key().as_ref();
        Self {
            public_key: STANDARD.encode(public),
            kid: URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, public)),
        }
    }

    fn approve(&self, host: &NativeHost) {
        host.cli(&[
            "credential",
            "add",
            "--kind",
            "owner",
            "--alg",
            "es256",
            "--public-key",
            &self.public_key,
            "--label",
            "Fixture phone",
            "--grant",
            "history.read",
            "--grant",
            "session.write",
            "--grant",
            "session.start",
            "--grant",
            "session.reopen",
        ]);
    }

    fn active(&self, host: &NativeHost) -> bool {
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM grants g JOIN credentials c USING(cred_id)
             WHERE c.cred_id='{}' AND c.revoked_at IS NULL AND g.revoked_at IS NULL AND g.session_id='*'",
            self.kid,
        )) == 4
    }
}

fn transport() -> serde_json::Value {
    json!({"candidate_ips": ["127.0.0.1"]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_withdrawal_survives_sender_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let central = start_central(&tmp.path().join("central")).await;
    let mut a = NativeHost::new(&tmp.path().join("a"), &central.url, transport());
    let mut b = NativeHost::new(&tmp.path().join("b"), &central.url, transport());
    a.start().await;
    b.start().await;
    let phone = Browser::new();
    phone.approve(&a);
    a.cli(&["machine", "pair", &b.id()]);
    b.cli(&["machine", "pair", &a.id()]);
    wait_until("paired host has phone access", 25, || phone.active(&b)).await;
    b.stop().await;
    a.revoke(&phone.kid);
    assert!(
        phone.active(&b),
        "offline receiver keeps its last verified state"
    );
    assert_eq!(
        a.authz_count("SELECT COUNT(*) FROM vouch_outbox WHERE op='withdraw'"),
        1
    );
    a.stop().await;
    // Make the persisted signature due for refresh without waiting an hour.
    a.authz_sql("UPDATE vouch_outbox SET queued_at=0, attempts=1 WHERE op='withdraw'");
    let seq = a.authz_count("SELECT seq FROM vouch_outbox WHERE op='withdraw'");
    let notice = "Browser key withdrawals pending: 1";
    let notices_before_restart = a.log().matches(notice).count();
    a.start().await;
    wait_until(
        "the restarted sender reports even previously attempted withdrawals",
        10,
        || a.log().matches(notice).count() > notices_before_restart,
    )
    .await;
    wait_until("queued withdrawal is refreshed after restart", 10, || {
        a.authz_count("SELECT COUNT(*) FROM vouch_outbox WHERE op='withdraw' AND queued_at>0") == 1
    })
    .await;
    assert_eq!(
        a.authz_count("SELECT seq FROM vouch_outbox WHERE op='withdraw'"),
        seq
    );
    b.start().await;
    wait_until("withdrawal reaches returning peer", 25, || {
        !phone.active(&b)
    })
    .await;
    wait_until(
        "the signed acknowledgment clears the withdrawal",
        10,
        || a.authz_count("SELECT COUNT(*) FROM vouch_outbox") == 0,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpair_keeps_independent_approval_and_local_removal_sticks() {
    let tmp = tempfile::tempdir().unwrap();
    let central = start_central(&tmp.path().join("central")).await;
    let mut a = NativeHost::new(&tmp.path().join("a"), &central.url, transport());
    let mut b = NativeHost::new(&tmp.path().join("b"), &central.url, transport());
    a.start().await;
    b.start().await;
    let shared = Browser::new();
    let approved_later = Browser::new();
    let removed = Browser::new();
    let cascaded = Browser::new();
    for key in [&shared, &approved_later, &removed, &cascaded] {
        key.approve(&a);
    }
    shared.approve(&b);
    a.cli(&["machine", "pair", &b.id()]);
    b.cli(&["machine", "pair", &a.id()]);
    wait_until("four approvals received", 25, || {
        b.authz_count("SELECT COUNT(*) FROM vouched_browser_keys WHERE withdrawn_at IS NULL") == 4
    })
    .await;
    approved_later.approve(&b);
    b.revoke(&removed.kid);
    a.stop().await;
    a.start().await;
    wait_until("startup resync acknowledged", 25, || {
        a.authz_count("SELECT COUNT(*) FROM vouch_outbox WHERE delivered_at IS NULL") == 0
    })
    .await;
    assert!(!removed.active(&b));
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM refused_browser_keys WHERE kid='{}'",
            removed.kid
        )),
        1
    );
    let unpair = b
        .command()
        .args(["--server", &central.url, "machine", "--runtime-dir"])
        .arg(&b.runtime)
        .args(["unpair", &a.id(), "--yes"])
        .output()
        .unwrap();
    assert!(unpair.status.success());
    let preview = String::from_utf8_lossy(&unpair.stderr);
    assert!(preview.contains(&format!("credential {} Fixture phone", cascaded.kid)));
    assert!(preview.contains(&format!(
        "browser Fixture phone ({}) vouched by ",
        cascaded.kid
    )));
    assert!(shared.active(&b));
    assert!(approved_later.active(&b));
    assert!(!cascaded.active(&b));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the released 0.80.0 binary"]
async fn released_080_peer_ignores_browser_vouches() {
    let tmp = tempfile::tempdir().unwrap();
    let central = start_central(&tmp.path().join("central")).await;
    let mut a = NativeHost::new(&tmp.path().join("a"), &central.url, transport());
    let mut b = NativeHost::new(&tmp.path().join("b"), &central.url, transport());
    b.binary =
        std::fs::canonicalize(std::env::var_os("CONVERSATIONS_TEST_080_BIN").unwrap()).unwrap();
    let version = b.command().arg("--version").output().unwrap();
    assert!(version.status.success());
    let version = String::from_utf8_lossy(&version.stdout);
    assert_eq!(
        version.split_whitespace().nth(1),
        Some("0.80.0"),
        "{version}"
    );
    a.start().await;
    b.start().await;
    a.cli(&["machine", "pair", &b.id()]);
    b.cli(&["machine", "pair", &a.id()]);
    let bid = b.id();
    let requests = central.recorded.relay_requests(&bid, "peer_challenge");
    let phone = Browser::new();
    phone.approve(&a);
    wait_until("new host handles the old host's signed refusal", 25, || {
        central.recorded.relay_requests(&bid, "peer_challenge") > requests
            && a.authz_count("SELECT COUNT(*) FROM vouch_outbox") == 0
    })
    .await;
    assert!(!phone.active(&b));
    assert!(!a.log().contains("Browser vouch"));
    assert!(!b.log().contains("unknown operation"));
}

/// An authentic inner statement survives a relay capture. These fixtures
/// re-inject its bytes behind the encrypted channel to exercise the receiver
/// independently of the sender's checks and the outer envelope's audience.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn received_vouches_fail_closed_on_replay_alteration_and_redirection() {
    use rusqlite::{params, Connection};
    let tmp = tempfile::tempdir().unwrap();
    let central = start_central(&tmp.path().join("central")).await;
    let mut a = NativeHost::new(&tmp.path().join("a"), &central.url, transport());
    let mut b = NativeHost::new(&tmp.path().join("b"), &central.url, transport());
    let mut c = NativeHost::new(&tmp.path().join("c"), &central.url, transport());
    a.start().await;
    b.start().await;
    c.start().await;
    let (aid, bid, cid) = (a.id(), b.id(), c.id());
    a.cli(&["machine", "pair", &bid]);
    b.cli(&["machine", "pair", &aid]);
    // C can choose to trust B, but starting a one-sided pairing
    // cannot grant C's browser access to B.
    c.cli(&["machine", "pair", &bid]);
    let unpaired_phone = Browser::new();
    unpaired_phone.approve(&c);
    wait_until("unpaired sender tried to reach B", 15, || {
        c.authz_count("SELECT COUNT(*) FROM vouch_outbox WHERE attempts>0") == 1
    })
    .await;
    assert!(!unpaired_phone.active(&b));

    let phone = Browser::new();
    phone.approve(&a);
    wait_until("vouch acknowledged and kept for withdrawal", 25, || {
        a.authz_count("SELECT COUNT(*) FROM vouch_outbox WHERE delivered_at IS NOT NULL") == 1
    })
    .await;
    assert!(phone.active(&b));
    assert!(
        !phone.active(&c),
        "same-account unpaired machine got access"
    );

    let db = Connection::open(a.runtime.join("authz.db")).unwrap();
    db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
    let (seq, payload, signature, queued): (i64, Vec<u8>, Vec<u8>, i64) = db.query_row(
        "SELECT seq,statement,signature,queued_at FROM vouch_outbox WHERE cred_id=?1 AND target_host_id=?2",
        params![phone.kid, bid],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    let inject = |target: &str, payload: &[u8]| {
        db.execute(
            "INSERT INTO vouch_outbox(target_host_id,cred_id,op,seq,statement,signature,queued_at)
             VALUES(?1,?2,'grant',?3,?4,?5,?6)",
            params![target, phone.kid, seq, payload, signature, queued],
        )
        .unwrap();
    };
    a.revoke(&phone.kid);
    wait_until("withdrawal acknowledged before replay", 25, || {
        a.authz_count("SELECT COUNT(*) FROM vouch_outbox") == 0
    })
    .await;
    assert!(!phone.active(&b));
    // Both owners pair while A's key is revoked. There is no current
    // approval to include in the pairing resync.
    c.cli(&["machine", "pair", &aid]);
    a.cli(&["machine", "pair", &cid]);
    // Only the fixture restores A's local database rows so we can exercise
    // B's firewall with a fresh outer envelope around old inner bytes.
    a.authz_sql(&format!(
        "BEGIN; UPDATE credentials SET revoked_at=NULL WHERE cred_id='{0}';
         UPDATE grants SET revoked_at=NULL WHERE cred_id='{0}'; COMMIT;",
        phone.kid,
    ));
    inject(&bid, &payload);
    wait_until("receiver processed an authentic stale grant", 25, || {
        a.authz_count("SELECT COUNT(*) FROM vouch_outbox WHERE delivered_at IS NOT NULL") == 1
    })
    .await;
    assert!(
        !phone.active(&b),
        "the stale grant revived a withdrawn credential"
    );

    // Remove only the fixture watermark so signature verification,
    // independently, must stop the altered statement.
    let receiver = Connection::open(b.runtime.join("authz.db")).unwrap();
    receiver
        .busy_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    receiver
        .execute("DELETE FROM vouch_rx_seq WHERE source_host_id=?1", [&aid])
        .unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    changed["label"] = json!("Altered fixture phone");
    db.execute("DELETE FROM vouch_outbox WHERE target_host_id=?1", [&bid])
        .unwrap();
    inject(&bid, &serde_json::to_vec(&changed).unwrap());
    wait_until("receiver answered the altered statement", 25, || {
        a.authz_count(&format!(
            "SELECT COUNT(*) FROM vouch_outbox WHERE target_host_id='{bid}' AND (attempts>0 OR delivered_at IS NOT NULL)"
        )) == 1
    })
    .await;
    assert!(!phone.active(&b), "an altered statement revived the key");
    db.execute("DELETE FROM vouch_outbox WHERE target_host_id=?1", [&bid])
        .unwrap();

    assert!(!phone.active(&c));
    db.execute("DELETE FROM vouch_outbox WHERE target_host_id=?1", [&cid])
        .unwrap();
    inject(&cid, &payload);
    wait_until("receiver answered the wrong-audience statement", 25, || {
        a.authz_count(&format!(
            "SELECT COUNT(*) FROM vouch_outbox WHERE target_host_id='{cid}' AND (attempts>0 OR delivered_at IS NOT NULL)"
        )) == 1
    })
    .await;
    assert!(!phone.active(&c), "a statement for B conferred access on C");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PRIVATE_TRANSPORT_CHROME and PRIVATE_TRANSPORT_NODE"]
async fn vouched_browser_controls_the_receiver_and_unpair_closes_its_channel() {
    let temp = tempfile::tempdir().unwrap();
    let node = rtc::required_env("PRIVATE_TRANSPORT_NODE");
    let chrome = rtc::required_env("PRIVATE_TRANSPORT_CHROME");
    let static_dir = rtc::build_static(&node, temp.path());
    let central = rtc::start_central(temp.path(), &static_dir).await;
    let mut a = NativeHost::new(&temp.path().join("a"), &central.url, transport());
    let mut b = NativeHost::new(&temp.path().join("b"), &central.url, transport());
    a.start().await;
    b.start().await;
    a.cli(&["machine", "pair", &b.id()]);
    b.cli(&["machine", "pair", &a.id()]);
    let mut browser =
        rtc::Browser::launch(&chrome, &temp.path().join("profile"), &central.url).await;
    let key = browser.run("return await pt.extraKey('phone');").await;
    let phone = Browser {
        kid: key["kid"].as_str().unwrap().to_owned(),
        public_key: key["public"].as_str().unwrap().to_owned(),
    };
    phone.approve(&a);
    wait_until("vouched key is available on B", 25, || phone.active(&b)).await;
    let db = rusqlite::Connection::open(b.runtime.join("authz.db")).unwrap();
    let public: Vec<u8> = db
        .query_row(
            "SELECT public_key FROM host_identity WHERE id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    rtc::pin_host(&mut browser, &b.id(), &URL_SAFE_NO_PAD.encode(public)).await;
    let opened = rtc::open_channel(&mut browser, "phone", "phone").await;
    assert!(
        opened["peer"].is_string(),
        "the vouched browser could not connect"
    );
    let session = uuid::Uuid::new_v4().to_string();
    let started = rtc::operate(
        &mut browser,
        "phone",
        "session.start",
        &session,
        &json!({"session": session, "agent": "claude"}),
    )
    .await;
    assert_eq!(rtc::status(&started), "executed");
    b.cli(&["machine", "unpair", &a.id(), "--yes"]);
    wait_until(
        "B closed the browser's existing channel after unpairing",
        10,
        || {
            b.log()
                .contains("Private connection closed: channel approval ended")
        },
    )
    .await;
    assert_eq!(
        browser
            .run(
                "const deadline = Date.now() + 8000;
         while (pt.channels.phone.open && Date.now() < deadline) {
           await new Promise(resolve => setTimeout(resolve, 100));
         }
         return pt.channels.phone.open;"
            )
            .await,
        json!(false)
    );
    assert!(!phone.active(&b));
}
