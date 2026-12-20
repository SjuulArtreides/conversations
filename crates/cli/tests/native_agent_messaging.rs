#![cfg(unix)]
//! Agent-to-agent messages between two REAL hosts travel on the encrypted
//! private channel, end to end: a REAL central server in process (router,
//! relay, SQLite, plus a recorder and optional hostile rewrites), REAL
//! `conversations host` processes, REAL `mcp serve` processes as
//! the agents run them, and recording stub `claude` agents. Only the agents are
//! stubbed; relay, crypto, hosts, wrappers and local databases are real.
//!
//! The direct case needs nothing external. The forced-TURN case needs a coturn
//! `turnserver` and refuses to run without it (it never substitutes a browser
//! helper or another TURN implementation):
//!
//! ```sh
//! cargo test -p conversations-cli --test native_agent_messaging -- --nocapture
//! NATIVE_AGENT_TURNSERVER=/path/to/turnserver \
//!   cargo test -p conversations-cli --test native_agent_messaging -- --ignored --nocapture
//! ```

#[path = "support/private_rtc.rs"]
#[allow(dead_code)]
mod rtc;

#[path = "support/native_hosts.rs"]
#[allow(dead_code)]
mod native;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use native::{evidence, start_central, wait_until, NativeHost, OwnedChild};
use serde_json::{json, Value};

/// Sending session on host A.
const S: &str = "0a6f3c2e-5b1d-4e8a-9c7f-1d2e3f4a5b6c";
/// Recipient session on host B, granted to A's agent key.
const T: &str = "7c1e9a4b-2d3f-4a5b-8c6d-9e0f1a2b3c4d";
/// Another session on host B, granted to A's agent key and then ungranted.
const U: &str = "e4d3c2b1-a0f9-4e8d-b7c6-a5b4c3d2e1f0";
/// Only ever in message text.
const SECRET: &str = "nativesecretpangolin";
const REPLY: &str = "replysecretaxolotl";
const LOST: &str = "lostacksecretnarwhal";
const LATE: &str = "offlinesecretokapi";
const TAMPERED: &str = "tamperedsecretquokka";
const STOLEN: &str = "substitutedsecretdugong";
const REVOKED: &str = "revokedsecretsaola";
const GRANTED: &str = "grantedsecretnumbat";
const UNGRANTED: &str = "ungrantedsecretquoll";
const TURN_USER: &str = "loopback";
const TURN_PASS: &str = "loopback-only-native-secret";

enum Mode {
    Direct,
    Turn { port: u16 },
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrapped_private_session_cannot_list_peers() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    // Give the directory a stored destination even though the calling wrapper is private.
    use conversations_server::{Repository, SqliteRepo};
    let repo = SqliteRepo::connect(&format!("sqlite://{}", central.db.display()))
        .await
        .unwrap();
    let peer = conversations_core::parse_session_str(
        None,
        &json!({
            "type": "user", "sessionId": T, "uuid": "fixture-message",
            "message": {"role": "user", "content": "fixture"}
        })
        .to_string(),
    )
    .unwrap();
    repo.upsert_session(
        "fixture@example.com",
        None,
        Some("fixture@example.com"),
        &peer,
    )
    .await
    .unwrap();
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, json!({}));
    host.start().await;
    host.start_session(S).await;
    let mut mcp = host.mcp(S, false, &[]).await;
    let error = mcp.tool("sessions_list", json!({})).await.unwrap_err();
    assert!(error.contains("The server directory has no record of this session."));
    assert!(error.contains("credential pair-peer"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_sessions_on_the_same_host_can_message_with_an_offline_pair() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut peer = NativeHost::new(&temp.path().join("b"), &central.url, transport);
    host.start().await;
    host.start_session(S).await;
    host.start_session(T).await;
    let mut sender = host.mcp(S, false, &[]).await;
    let mut recipient = host.mcp(T, false, &[]).await;

    assert_eq!(
        native::ask_host(
            &host.runtime.join("host.sock"),
            json!({"type": "owner_rename", "session": T, "title": "Local review"}),
        )["type"],
        "owner_rename_applied",
    );
    let unpaired = sender.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(unpaired["sessions"][0]["session_id"], T);
    assert_eq!(unpaired["central_status"], "source_not_listed");

    peer.start().await;
    let peer_id = peer.id();
    let host_id = host.id();
    host.cli(&["machine", "pair", &peer_id]);
    peer.cli(&["machine", "pair", &host_id]);
    peer.stop().await;

    let listed = sender.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(listed["unreachable_machines"].as_array().unwrap().len(), 1);
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
    let local = &listed["sessions"][0];
    assert_eq!(local["session_id"], T);
    assert_eq!(local["local"], true);
    assert_eq!(local["title"], "Local review");

    let remote_requests = central.recorded.relay_requests(&peer_id, "peer_challenge");
    let sent = sender.send_message(T, SECRET, "local", None).await.unwrap();
    let id = sent["id"].as_str().unwrap();
    assert_eq!(sent["status"], "queued");
    let retry = sender.send_message(T, SECRET, "local", None).await.unwrap();
    assert_eq!(retry["id"], id);
    let inbox = recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["text"], SECRET);
    recipient
        .send_message(S, REPLY, "local-reply", Some(id))
        .await
        .unwrap();
    assert_eq!(
        sender.receive(&[]).await.unwrap()["messages"][0]["text"],
        REPLY
    );
    let status = sender.status(id).await.unwrap();
    assert_eq!(status["status"], "acknowledged");
    assert_eq!(status["stale"], false);
    assert_eq!(
        central.recorded.relay_requests(&peer_id, "peer_challenge"),
        remote_requests
    );
    let pending = sender
        .send_message(T, "withdraw this message", "pending", None)
        .await
        .unwrap();
    host.authz_sql(&format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES('guestcred','agent','ed25519',x'deadbeef','guest','session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{T}','session.write',0,NULL);"
    ));
    let listed = sender.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(listed["sessions"], json!([]));
    let refused = sender
        .send_message(T, SECRET, "guest", None)
        .await
        .unwrap_err();
    assert!(
        refused.contains("matching sharing permissions"),
        "{refused}"
    );
    assert_eq!(recipient.receive(&[]).await.unwrap()["messages"], json!([]));
    assert_eq!(
        sender
            .status(pending["id"].as_str().unwrap())
            .await
            .unwrap()["status"],
        "revoked"
    );
    for marker in [SECRET, REPLY, T] {
        assert!(central.recorded.containing(marker).is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_machine_agent_key_is_refused_by_name_until_it_is_rotated() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut peer = NativeHost::new(&temp.path().join("b"), &central.url, transport);
    host.start().await;
    host.start_session(S).await;
    host.start_session(T).await;
    peer.start().await;
    let (host_id, peer_id) = (host.id(), peer.id());
    host.cli(&["machine", "pair", &peer_id]);
    peer.cli(&["machine", "pair", &host_id]);
    let mut sender = host.mcp(S, false, &[]).await;
    let mut recipient = host.mcp(T, false, &[]).await;

    let sent = sender
        .send_message(T, SECRET, "before", None)
        .await
        .unwrap();
    assert_eq!(sent["status"], "queued");
    let first_id = sent["id"].as_str().unwrap().to_owned();
    let inbox = recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"][0]["text"], SECRET);
    let pending = sender
        .send_message(T, "signed with the first key", "pending", None)
        .await
        .unwrap();

    // Replacing a key that is still approved revokes it, and what it signed.
    let first = host.agent_key().1;
    let rotated = host.cli(&["credential", "rotate-agent-key", "--yes"]);
    assert!(
        rotated.contains(&format!("Old key id: {first} (revoked here: ")),
        "{rotated}"
    );
    assert!(
        rotated.contains("Paired machines still trust the old key. Now, run this on each one:")
            && rotated.contains(&format!(": conversations machine pair {host_id}")),
        "{rotated}"
    );
    assert!(
        rotated.contains("The host reconnected to the server with the new key"),
        "{rotated}"
    );
    let (second_public, second) = host.agent_key();
    assert_ne!(second, first);
    assert!(
        !central.recorded.containing(&second_public).is_empty(),
        "the host was not asked to publish the new key"
    );
    assert_eq!(
        recipient.receive(&[&first_id]).await.unwrap()["messages"],
        json!([])
    );
    let sent = sender.send_message(T, REPLY, "after", None).await.unwrap();
    assert_eq!(sent["status"], "queued");
    let status = sender
        .status(pending["id"].as_str().unwrap())
        .await
        .unwrap();
    // Same host: this host's own inbox answers for the replaced key.
    assert_eq!(status["status"], "revoked", "{status}");
    assert_eq!(status["stale"], false, "{status}");
    let inbox = recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"][0]["text"], REPLY);
    let reply_id = inbox["messages"][0]["id"].as_str().unwrap().to_owned();

    // The paired machine refuses the new key until the printed step is run.
    let listed = sender.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(
        listed["unreachable_machines"].as_array().unwrap().len(),
        1,
        "{listed}"
    );
    peer.cli(&["machine", "pair", &host_id]);
    let listed = sender.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(
        listed["reachable_machines"].as_array().unwrap().len(),
        1,
        "{listed}"
    );

    // A revoked key is refused by name before anything is signed or stored.
    host.revoke(&second);
    let sends = host.authz_count("SELECT COUNT(*) FROM agent_sends");
    let refused = sender
        .send_message(T, REVOKED, "revoked", None)
        .await
        .unwrap_err();
    assert!(
        refused.contains(&format!(
            "This machine's agent key ({second}) was revoked on"
        )),
        "{refused}"
    );
    assert!(
        refused.contains("Run `conversations credential rotate-agent-key`"),
        "{refused}"
    );
    assert_eq!(host.authz_count("SELECT COUNT(*) FROM agent_sends"), sends);

    // Approving the machine's own key by hand cannot bring it back.
    let added = host
        .command()
        .args(["--server", &central.url, "credential", "--runtime-dir"])
        .arg(&host.runtime)
        .args(["add", "--kind", "agent", "--public-key", &second_public])
        .args(["--label", "again", "--grant", &format!("session.write:{T}")])
        .output()
        .unwrap();
    assert!(!added.status.success());
    assert!(
        String::from_utf8_lossy(&added.stderr).contains("rotate-agent-key"),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );

    let rotated = host.cli(&["credential", "rotate-agent-key", "--yes"]);
    assert!(
        rotated.contains(&format!("Old key id: {second}\n")),
        "{rotated}"
    );
    let sent = sender
        .send_message(T, GRANTED, "rotated", None)
        .await
        .unwrap();
    assert_eq!(sent["status"], "queued");
    assert_eq!(
        recipient.receive(&[&reply_id]).await.unwrap()["messages"][0]["text"],
        GRANTED
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_in_a_wrapped_zsh_binds_one_thread_and_exchanges_local_messages() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, json!({}));
    host.start().await;
    host.start_session(S).await;
    host.start_zsh_session(T).await;
    assert_eq!(
        native::ask_host(
            &host.runtime.join("host.sock"),
            json!({"type": "owner_rename", "session": T, "title": "Registry Operator"}),
        )["type"],
        "owner_rename_applied",
    );

    let mut recipient = host.mcp(S, false, &[]).await;
    let before_binding = recipient
        .tool("sessions_list", json!({}))
        .await
        .unwrap_err();
    assert!(
        before_binding.contains("no record of this session"),
        "the only other session is an unbound zsh and must stay undiscoverable: {before_binding}"
    );

    let mut wrapped = host.mcp_codex(T).await;
    let listed = wrapped
        .codex_tool("sessions_list", json!({}), U)
        .await
        .unwrap();
    assert!(listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["session_id"] == S));

    let peers = recipient.tool("sessions_list", json!({})).await.unwrap();
    let wrapped_peer = peers["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == T)
        .unwrap();
    assert_eq!(wrapped_peer["title"], "Registry Operator");
    assert_eq!(wrapped_peer["agent"], "zsh");

    let sent = recipient
        .send_message(T, SECRET, "wrapped-zsh-message", None)
        .await
        .unwrap();
    let inbox = wrapped
        .codex_tool(
            "messages_receive",
            json!({"acknowledge": [], "wait_seconds": 0}),
            U,
        )
        .await
        .unwrap();
    assert_eq!(inbox["messages"][0]["text"], SECRET);
    wrapped
        .codex_tool(
            "messages_send",
            json!({"recipient_session_id": S, "text": REPLY, "idempotency_key": "wrapped-zsh-reply", "reply_to": sent["id"]}),
            U,
        )
        .await
        .unwrap();
    let inbox = recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"][0]["text"], REPLY);

    let other_thread = wrapped
        .codex_tool("sessions_list", json!({}), S)
        .await
        .unwrap_err();
    assert!(
        other_thread.contains("another native thread"),
        "{other_thread}"
    );

    let second_wrapper = "99999999-9999-4999-8999-999999999999";
    host.start_zsh_session(second_wrapper).await;
    host.authz_sql(&format!("DELETE FROM native_bindings WHERE native='{S}'"));
    let mut other_wrapper = host.mcp_codex(second_wrapper).await;
    let owned = other_wrapper
        .codex_tool("sessions_list", json!({}), S)
        .await
        .unwrap_err();
    assert!(owned.contains("already belongs"), "{owned}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_reply_to_an_offline_sender_is_queued_for_restart() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut offline_machine = NativeHost::new(&temp.path().join("b"), &central.url, transport);
    host.start().await;
    offline_machine.start().await;
    host.start_session(S).await;
    host.start_session(T).await;
    let (host_id, offline_id) = (host.id(), offline_machine.id());
    host.cli(&["machine", "pair", &offline_id]);
    offline_machine.cli(&["machine", "pair", &host_id]);
    offline_machine.stop().await;

    let mut sender = host.mcp(T, false, &[]).await;
    let mut recipient = host.mcp(S, false, &[]).await;
    let original = sender
        .send_message(S, SECRET, "offline-original", None)
        .await
        .unwrap();
    let original_id = original["id"].as_str().unwrap();
    assert_eq!(
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_targets WHERE session_id='{T}'"
        )),
        0,
        "this regression needs an unpinned local sender"
    );
    sender.close().await;

    let pid = std::fs::read_to_string(host.stubs.join(format!("claude.pid.{T}"))).unwrap();
    assert!(std::process::Command::new("/bin/kill")
        .args(["-TERM", pid.trim()])
        .status()
        .unwrap()
        .success());
    wait_until("the sender left the live host directory", 10, || {
        let status = native::ask_host(&host.runtime.join("host.sock"), json!({"type": "status"}));
        status["sessions"]
            .as_array()
            .is_some_and(|sessions| sessions.iter().all(|session| session["launch"]["id"] != T))
    })
    .await;

    let new_message = recipient
        .send_message(T, "do not queue a new message", "offline-new", None)
        .await
        .unwrap_err();
    assert!(
        new_message.contains("verified paired-machine directory"),
        "{new_message}"
    );
    recipient
        .send_message(
            T,
            "forged reply",
            "offline-forged",
            Some("not-an-inbox-message"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_targets WHERE session_id='{T}'"
        )),
        0,
        "a forged reply must not pin the recipient"
    );
    assert_eq!(
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM grants WHERE session_id='{T}'"
        )),
        0,
        "a forged reply must not grant recipient write access"
    );

    let reply = recipient
        .send_message(T, REPLY, "offline-reply", Some(original_id))
        .await
        .unwrap();
    assert_eq!(reply["status"], "queued", "{reply}");
    let after_reply = recipient
        .send_message(T, "still offline", "offline-new-after-reply", None)
        .await
        .unwrap_err();
    assert!(
        after_reply.contains("offline local session"),
        "{after_reply}"
    );
    assert_eq!(
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE session_id='{T}' AND state='queued'"
        )),
        1
    );

    host.restart_session(T).await;
    let mut restarted = host.mcp(T, false, &[]).await;
    let inbox = restarted.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1, "{inbox}");
    assert_eq!(inbox["messages"][0]["text"], REPLY);
    assert_eq!(
        restarted.status(original_id).await.unwrap()["status"],
        "acknowledged"
    );
    for marker in [SECRET, REPLY, T] {
        assert!(central.recorded.containing(marker).is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_local_retry_reuses_the_admitted_send() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, json!({}));
    host.start().await;
    host.start_session(S).await;
    host.start_session(T).await;
    let mut sender = host.mcp(S, false, &[]).await;
    let original = sender
        .send_message(T, SECRET, "offline-idempotent-retry", None)
        .await
        .unwrap();
    let original_id = original["id"].as_str().unwrap();

    let pid = std::fs::read_to_string(host.stubs.join(format!("claude.pid.{T}"))).unwrap();
    assert!(std::process::Command::new("/bin/kill")
        .args(["-TERM", pid.trim()])
        .status()
        .unwrap()
        .success());
    wait_until("the recipient left the live host directory", 10, || {
        let status = native::ask_host(&host.runtime.join("host.sock"), json!({"type": "status"}));
        status["sessions"]
            .as_array()
            .is_some_and(|sessions| sessions.iter().all(|session| session["launch"]["id"] != T))
    })
    .await;

    let retry = sender
        .send_message(T, SECRET, "offline-idempotent-retry", None)
        .await
        .unwrap();
    assert_eq!(retry["id"], original_id);
    assert_eq!(retry["status"], "queued");
    assert_eq!(
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE session_id='{T}'"
        )),
        1,
        "an idempotent retry must not admit a duplicate"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_reply_is_not_captured_by_an_offline_local_session_with_the_same_id() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut remote = NativeHost::new(&temp.path().join("b"), &central.url, transport);
    host.start().await;
    remote.start().await;
    host.start_session(S).await;
    host.start_session(T).await;
    remote.start_session(T).await;
    let (host_id, remote_id) = (host.id(), remote.id());
    host.cli(&["machine", "pair", &remote_id]);
    remote.cli(&["machine", "pair", &host_id]);

    let mut remote_sender = remote.mcp(T, false, &[]).await;
    let original = remote_sender
        .send_message(S, SECRET, "remote-collision-original", None)
        .await
        .unwrap();
    let original_id = original["id"].as_str().unwrap();
    let mut recipient = host.mcp(S, false, &[]).await;
    let inbox = recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"][0]["sender_session_id"], T);
    remote_sender.close().await;

    let pid = std::fs::read_to_string(host.stubs.join(format!("claude.pid.{T}"))).unwrap();
    assert!(std::process::Command::new("/bin/kill")
        .args(["-TERM", pid.trim()])
        .status()
        .unwrap()
        .success());
    wait_until(
        "the colliding local session left the live directory",
        10,
        || {
            let status =
                native::ask_host(&host.runtime.join("host.sock"), json!({"type": "status"}));
            status["sessions"]
                .as_array()
                .is_some_and(|sessions| sessions.iter().all(|session| session["launch"]["id"] != T))
        },
    )
    .await;

    let reply = recipient
        .send_message(T, REPLY, "remote-collision-reply", Some(original_id))
        .await
        .unwrap();
    assert_eq!(reply["status"], "queued", "{reply}");
    let mut remote_recipient = remote.mcp(T, false, &[]).await;
    let inbox = remote_recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1, "{inbox}");
    assert_eq!(inbox["messages"][0]["text"], REPLY);
    assert_eq!(
        host.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE session_id='{T}'"
        )),
        0,
        "the remote reply must not enter the colliding local inbox"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_messaging_requires_matching_shared_credentials_and_permissions() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut peer = NativeHost::new(&temp.path().join("b"), &central.url, transport);
    host.start().await;
    for session in [S, T, U] {
        host.start_session(session).await;
    }
    peer.start().await;
    let peer_id = peer.id();
    let host_id = host.id();
    host.cli(&["machine", "pair", &peer_id]);
    peer.cli(&["machine", "pair", &host_id]);
    let remote_requests = central.recorded.relay_requests(&peer_id, "peer_challenge");

    let mut sender = host.mcp(S, false, &[]).await;
    let mut recipient = host.mcp(T, false, &[]).await;
    let owner_only = sender
        .send_message(T, "private before sharing", "owner-only", None)
        .await
        .unwrap();

    host.authz_sql(&format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES
         ('guest-a','owner','ed25519',x'deadbeef','Guest','history.read,session.write',0,'raw_key'),
         ('guest-b','owner','ed25519',x'deadface','Guest','history.read,session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at) VALUES
         ('guest-a','{S}','history.read',0), ('guest-a','{S}','session.write',0),
         ('guest-a','{T}','history.read',0), ('guest-a','{T}','session.write',0),
         ('guest-b','{U}','history.read',0), ('guest-b','{U}','session.write',0);"
    ));
    let listed = sender.tool("sessions_list", json!({})).await.unwrap();
    let sessions = listed["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{listed}");
    assert_eq!(sessions[0]["session_id"], T);
    assert_eq!(listed["remote_status"], "source_allows_guest_typing");
    assert!(sender
        .send_message(U, SECRET, "different-key", None)
        .await
        .is_err());

    let sent = sender
        .send_message(T, SECRET, "shared", None)
        .await
        .unwrap();
    let id = sent["id"].as_str().unwrap();
    let inbox = recipient.receive(&[]).await.unwrap();
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["messages"][0]["text"], SECRET);
    assert_eq!(
        sender
            .status(owner_only["id"].as_str().unwrap())
            .await
            .unwrap()["status"],
        "revoked",
    );
    recipient
        .send_message(S, REPLY, "shared-reply", Some(id))
        .await
        .unwrap();
    assert_eq!(
        sender.receive(&[]).await.unwrap()["messages"][0]["text"],
        REPLY
    );
    assert_eq!(sender.status(id).await.unwrap()["status"], "acknowledged");
    let pending = sender
        .send_message(T, SECRET, "before-access-change", None)
        .await
        .unwrap();

    host.authz_sql(&format!(
        "UPDATE grants SET revoked_at=1 WHERE cred_id='guest-a' AND session_id='{T}' AND cap='history.read';"
    ));
    assert!(sender.tool("sessions_list", json!({})).await.is_err());
    assert!(sender
        .send_message(T, SECRET, "different-permissions", None)
        .await
        .is_err());
    assert_eq!(recipient.receive(&[]).await.unwrap()["messages"], json!([]));
    assert_eq!(
        sender
            .status(pending["id"].as_str().unwrap())
            .await
            .unwrap()["status"],
        "revoked"
    );
    assert_eq!(
        central.recorded.relay_requests(&peer_id, "peer_challenge"),
        remote_requests
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_mcp_discovery_uses_current_pairings_and_pinned_answers() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&temp.path().join("b"), &central.url, transport.clone());
    let mut c = NativeHost::new(&temp.path().join("c"), &central.url, transport);
    a.start().await;
    b.start().await;
    c.start().await;
    a.start_session(S).await;
    c.start_session(U).await;
    let b_id = b.id();
    let c_id = c.id();
    let a_id = a.id();
    let mut mcp = a.mcp(S, false, &[]).await;
    let unpaired = mcp.tool("sessions_list", json!({})).await.unwrap_err();
    assert!(
        unpaired.contains("has no record of this session"),
        "{unpaired}"
    );
    assert_eq!(central.recorded.relay_requests(&b_id, "peer_challenge"), 0);

    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    let empty = mcp.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(empty["sessions"], json!([]), "{empty}");
    assert_eq!(empty["unreachable_machines"], json!([]));
    let empty_machine = empty["reachable_machines"][0].clone();

    b.start_session(T).await;
    let title = "private machine B title";
    assert_eq!(
        native::ask_host(
            &b.runtime.join("host.sock"),
            json!({"type":"owner_rename", "session":T, "title":title}),
        )["type"],
        "owner_rename_applied"
    );

    let old_challenge = std::sync::Arc::new(std::sync::Mutex::new(None));
    let captured = old_challenge.clone();
    *central.hostile.answer.lock().unwrap() = Some(Box::new(move |value| {
        if value["type"] == "peer_challenge" {
            *captured.lock().unwrap() = Some(value.clone());
        }
    }));
    let listed = mcp.tool("sessions_list", json!({})).await.unwrap();
    *central.hostile.answer.lock().unwrap() = None;
    let rows = listed["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    let row = &rows[0];
    assert_eq!(row["session_id"], T);
    assert_eq!(row["title"], title);
    assert_eq!(row["agent"], "claude");
    assert_eq!(row["owner"], "you");
    assert_eq!(row["cwd"], b.work.to_str().unwrap());
    assert_eq!(row["connected"], true);
    assert!(row["last_seen_at"].is_string());
    let machine = row["machine"].clone();
    assert_eq!(machine, empty_machine);
    assert_eq!(listed["reachable_machines"], json!([machine]));
    assert!(machine["label"]
        .as_str()
        .is_some_and(|label| !label.is_empty()));
    assert!(machine["fingerprint"].is_string());
    assert_eq!(listed["central_status"], "source_not_listed");
    assert!(listed.get("central_error").is_none());
    assert_eq!(listed["unreachable_machines"], json!([]));
    for private in [title, b.work.to_str().unwrap(), T] {
        assert!(
            central.recorded.containing(private).is_empty(),
            "{private} reached central"
        );
    }
    assert_eq!(central.recorded.relay_requests(&c_id, "peer_challenge"), 0);

    let mut recipient = b.mcp(T, false, &[]).await;
    let sent = mcp.send_message(T, SECRET, "paired", None).await.unwrap();
    let id = sent["id"].as_str().unwrap();
    assert_eq!(sent["status"], "queued");
    let retry = mcp.send_message(T, SECRET, "paired", None).await.unwrap();
    assert_eq!(retry["id"], id);
    assert_eq!(b.authz_count("SELECT COUNT(*) FROM agent_message_audit"), 1);
    assert_eq!(
        recipient.receive(&[]).await.unwrap()["messages"][0]["text"],
        SECRET
    );
    recipient
        .send_message(S, REPLY, "paired-reply", Some(id))
        .await
        .unwrap();
    assert_eq!(
        mcp.receive(&[]).await.unwrap()["messages"][0]["text"],
        REPLY
    );
    let status = mcp.status(id).await.unwrap();
    assert_eq!(status["status"], "acknowledged");
    assert_eq!(status["stale"], false);
    let audit: (String, String, i64, String, String) = rusqlite::Connection::open(b.runtime.join("authz.db")).unwrap()
        .query_row("SELECT source_machine,source_session,admitted_at,agent,cwd FROM agent_message_audit WHERE message_id=?1", [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
    assert_eq!(audit.0, a_id);
    assert_eq!(audit.1, S);
    assert!(audit.2 > 0);
    assert_eq!(audit.3, "claude");
    assert_eq!(audit.4, b.work.to_str().unwrap());
    for private in [SECRET, REPLY, T] {
        assert!(central.recorded.containing(private).is_empty());
    }
    assert!(mcp.send_message(U, SECRET, "unpaired", None).await.is_err());
    // A read-only publication and a second fully approved device leave the
    // paired route available in both directions.
    b.cli(&["history", "status", T]);
    let history = rusqlite::Connection::open(b.runtime.join("history.db")).unwrap();
    history.execute(r#"INSERT INTO publications(session_id,phase,rev,server,updated_at,audience) VALUES(?1,'publishing',1,'fixture',1,'{"visibility":"organization"}')"#, [T]).unwrap();
    use base64::{
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        Engine,
    };
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let browser =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let public = browser.public_key().as_ref();
    let kid = URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, public));
    let key = STANDARD.encode(public);
    b.cli(&[
        "credential",
        "add",
        "--kind",
        "owner",
        "--alg",
        "es256",
        "--public-key",
        &key,
        "--label",
        "second account",
        "--grant",
        "history.read",
        "--grant",
        "session.write",
        "--grant",
        "session.start",
        "--grant",
        "session.reopen",
    ]);
    assert_eq!(
        recipient.tool("sessions_list", json!({})).await.unwrap()["sessions"][0]["session_id"],
        S
    );
    mcp.send_message(T, SECRET, "before-grant", None)
        .await
        .unwrap();
    let db = rusqlite::Connection::open(b.runtime.join("authz.db")).unwrap();
    db.execute(
        "UPDATE grants SET revoked_at=1 WHERE cred_id=?1 AND cap='session.start'",
        [&kid],
    )
    .unwrap();
    let refusal = "Other people can type into this session";
    assert!(recipient
        .tool("sessions_list", json!({}))
        .await
        .unwrap_err()
        .contains(refusal));
    db.execute(
        "UPDATE grants SET session_id=?1 WHERE cred_id=?2 AND cap='session.write'",
        [T, &kid],
    )
    .unwrap();
    assert!(recipient
        .tool("sessions_list", json!({}))
        .await
        .unwrap_err()
        .contains(refusal));
    assert!(recipient
        .send_message(S, REPLY, "guest-source", None)
        .await
        .unwrap_err()
        .contains(refusal));
    assert_eq!(recipient.receive(&[]).await.unwrap()["messages"], json!([]));
    assert_eq!(
        mcp.tool("sessions_list", json!({})).await.unwrap()["sessions"],
        json!([])
    );
    assert!(mcp
        .send_message(T, SECRET, "guest-target", None)
        .await
        .is_err());
    b.revoke(&kid);
    assert_eq!(
        recipient.tool("sessions_list", json!({})).await.unwrap()["sessions"][0]["session_id"],
        S
    );
    recipient
        .send_message(S, REPLY, "after-revoke", None)
        .await
        .unwrap();

    recipient.close().await;

    let old_challenge = old_challenge.lock().unwrap().take().unwrap();
    *central.hostile.answer.lock().unwrap() = Some(Box::new(move |value| {
        if value["type"] == "peer_challenge" {
            *value = old_challenge.clone();
        }
    }));
    let replayed = mcp.tool("sessions_list", json!({})).await.unwrap();
    assert!(mcp.send_message(T, SECRET, "replayed", None).await.is_err());
    assert_eq!(b.authz_count("SELECT COUNT(*) FROM agent_message_audit"), 2);
    *central.hostile.answer.lock().unwrap() = None;
    assert_eq!(replayed["sessions"], json!([]), "{replayed}");
    assert_eq!(
        replayed["unreachable_machines"][0]["reason"],
        "the challenge is not for this request"
    );

    *central.hostile.answer.lock().unwrap() = Some(Box::new(|value| {
        if value["type"] == "peer_answer" {
            let sdp = value["sdp"].as_str().unwrap().to_owned();
            value["sdp"] = json!(sdp.replacen("a=", "a=x-tampered:1\r\na=", 1));
        }
    }));
    let tampered = mcp.tool("sessions_list", json!({})).await.unwrap();
    assert!(mcp.send_message(T, SECRET, "tampered", None).await.is_err());
    assert_eq!(b.authz_count("SELECT COUNT(*) FROM agent_message_audit"), 2);
    *central.hostile.answer.lock().unwrap() = None;
    assert_eq!(tampered["sessions"], json!([]), "{tampered}");
    assert_eq!(
        tampered["unreachable_machines"][0]["reason"],
        "the answer does not match what the recipient host signed"
    );
    assert_eq!(
        tampered["unreachable_machines"][0]["label"],
        machine["label"]
    );

    *central.hostile.reroute_peer.lock().unwrap() = Some((b_id.clone(), c_id.clone()));
    let redirected = mcp.tool("sessions_list", json!({})).await.unwrap();
    assert!(mcp
        .send_message(T, SECRET, "redirected", None)
        .await
        .is_err());
    assert_eq!(b.authz_count("SELECT COUNT(*) FROM agent_message_audit"), 2);
    *central.hostile.reroute_peer.lock().unwrap() = None;
    assert_eq!(redirected["sessions"], json!([]), "{redirected}");
    assert_eq!(
        redirected["unreachable_machines"][0]["reason"],
        "not signed by the paired recipient host"
    );
    assert_eq!(
        redirected["unreachable_machines"][0]["fingerprint"],
        machine["fingerprint"]
    );

    // A second paired host must still be discovered while B is offline.
    // Pairing spreads to existing peers, so add C only after the unpaired checks.
    a.cli(&["machine", "pair", &c_id]);
    c.cli(&["machine", "pair", &a_id]);
    // Both hosts have a copy of T. Hiding B must not make the sender route
    // a message intended for the previously discovered B to C.
    c.authz_sql(&format!(
        "INSERT INTO sessions(session_id, agent, cwd, launcher, origin, created_at, updated_at)
         SELECT '{T}', agent, cwd, launcher, origin, created_at, updated_at FROM sessions WHERE session_id='{U}'"
    ));
    assert!(mcp
        .send_message(T, SECRET, "duplicate", None)
        .await
        .unwrap_err()
        .contains("multiple paired machines"));
    b.stop().await;
    assert!(mcp
        .send_message(T, SECRET, "hidden-original", None)
        .await
        .unwrap_err()
        .contains("previously confirmed"));
    assert_eq!(c.authz_count("SELECT COUNT(*) FROM agent_inbox"), 0);
    c.authz_sql(&format!("DELETE FROM sessions WHERE session_id='{T}'"));
    // Include archived rows and more than one wire page on C.
    let archived: Vec<_> = (0..8).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    for id in &archived {
        c.authz_sql(&format!(
            "INSERT INTO sessions(session_id, agent, cwd, launcher, adk_statusline, origin, created_at, updated_at)
             SELECT '{id}', agent, cwd, launcher, adk_statusline, origin, created_at - 1, updated_at
             FROM sessions WHERE session_id = '{U}'"
        ));
    }
    let offline = mcp.tool("sessions_list", json!({})).await.unwrap();
    let rows = offline["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 9, "{offline}");
    assert_eq!(rows[0]["session_id"], U);
    for id in archived {
        assert!(rows
            .iter()
            .any(|row| row["session_id"] == id && row["connected"] == false));
    }
    assert_eq!(
        offline["unreachable_machines"][0]["label"],
        machine["label"]
    );
    assert_eq!(
        offline["unreachable_machines"][0]["fingerprint"],
        machine["fingerprint"]
    );

    b.start().await;
    // Drop B's unpair notification so A still has its local pairing and tries
    // B again. B must independently refuse the now-revoked requester.
    *central.hostile.reroute_peer.lock().unwrap() = Some((a_id.clone(), c_id));
    b.cli(&["machine", "unpair", &a_id, "--yes"]);
    *central.hostile.reroute_peer.lock().unwrap() = None;
    assert!(mcp.send_message(T, SECRET, "revoked", None).await.is_err());
    assert_eq!(mcp.status(id).await.unwrap()["stale"], true);
    let revoked = mcp.tool("sessions_list", json!({})).await.unwrap();
    let rows = revoked["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 9, "{revoked}");
    assert_eq!(rows[0]["session_id"], U);
    assert_eq!(
        revoked["unreachable_machines"][0]["fingerprint"],
        machine["fingerprint"]
    );
}

/// Run with release binaries, each in a separate disposable runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires 0.74.x and discovery-only host binaries"]
async fn mixed_paired_messaging_versions() {
    for (version, variable) in [
        ("0.74", "CONVERSATIONS_TEST_074_BIN"),
        ("0.76", "CONVERSATIONS_TEST_DISCOVERY_BIN"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let central = start_central(&temp.path().join("central")).await;
        let transport = json!({"candidate_ips": ["127.0.0.1"]});
        let mut a = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
        let mut b = NativeHost::new(&temp.path().join("b"), &central.url, transport);
        b.binary = std::fs::canonicalize(std::env::var_os(variable).expect(variable)).unwrap();
        let build = b.command().arg("--version").output().unwrap();
        assert!(build.status.success());
        assert!(
            String::from_utf8_lossy(&build.stdout)
                .starts_with(&format!("conversations {version}.")),
            "{variable} must contain the {version}.x release"
        );
        a.start().await;
        b.start().await;
        a.start_session(S).await;
        b.start_session(T).await;
        a.cli(&["machine", "pair", &b.id()]);
        b.cli(&["machine", "pair", &a.id()]);
        let mut new = a.mcp(S, false, &[]).await;
        let mut old = b.mcp(T, false, &[]).await;
        let forward = new
            .send_message(T, SECRET, "forward", None)
            .await
            .unwrap_err();
        let reverse = old
            .send_message(S, REPLY, "reverse", None)
            .await
            .unwrap_err();
        if version == "0.76" {
            assert!(
                forward.contains("does not support paired-machine messaging"),
                "{forward}"
            );
        } else {
            assert!(
                forward.contains("verified paired-machine directory"),
                "{forward}"
            );
        }
        assert!(reverse.contains("not paired"), "{reverse}");
        assert_eq!(b.authz_count("SELECT COUNT(*) FROM agent_inbox"), 0);
        assert_eq!(a.authz_count("SELECT COUNT(*) FROM agent_inbox"), 0);
    }
}

/// Exercise the released 0.80 peer and a running MCP across a local upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires CONVERSATIONS_TEST_080_BIN (a released 0.80.0 host)"]
async fn mixed_paired_directory_messaging_and_upgrade_with_released_080() {
    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&temp.path().join("b"), &central.url, transport.clone());
    let mut c = NativeHost::new(&temp.path().join("c"), &central.url, transport);
    b.binary =
        std::fs::canonicalize(std::env::var_os("CONVERSATIONS_TEST_080_BIN").unwrap()).unwrap();
    let version = b.command().arg("--version").output().unwrap();
    assert!(version.status.success());
    let version = String::from_utf8(version.stdout).unwrap();
    assert_eq!(version.split_whitespace().nth(1), Some("0.80.0"));
    a.start().await;
    b.start().await;
    a.start_session(S).await;
    let (a_id, b_id) = (a.id(), b.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);

    let mut mcp = a.mcp(S, false, &[]).await;
    let start = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "write a poem",
                "agent": "claude",
                "machine": b_id,
                "idempotency_key": "older-target",
            }),
        )
        .await
        .unwrap_err();
    assert!(start.contains("update its Conversations host"), "{start}");

    // The rejected start still has a source routing row. The end must reach
    // the old host through the same private channel and explain the upgrade.
    let child: String = rusqlite::Connection::open(a.runtime.join("authz.db"))
        .unwrap()
        .query_row(
            "SELECT child_session_id FROM paired_start_sends WHERE source_session=?1 AND idem='older-target'",
            [S],
            |row| row.get(0),
        )
        .unwrap();
    let end = mcp
        .tool("sessions_end", json!({"session_id": child}))
        .await
        .unwrap_err();
    assert!(end.contains("update its Conversations host"), "{end}");
    assert!(!b.stubs.join("claude.runs").exists());

    b.start_session(T).await;
    c.start().await;
    c.start_session(U).await;
    c.cli(&["machine", "pair", &a_id]);
    a.cli(&["machine", "pair", &c.id()]);
    let mut c_tools = c.mcp(U, false, &[]).await;
    let paired = c_tools
        .tool(
            "sessions_handoff",
            json!({
                "brief": "make the new host directory include a paired child",
                "agent": "claude",
                "machine": a_id,
                "idempotency_key": "mixed-directory-paired-child",
            }),
        )
        .await
        .unwrap();
    let paired_child = paired["session_id"].as_str().unwrap();
    assert_eq!(a.authz_count(&format!("SELECT COUNT(*) FROM paired_session_starts WHERE child_session_id='{paired_child}' AND state='started'")), 1);

    let has_session = |list: &Value, id: &str| {
        list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["session_id"] == id)
    };
    let mut old_tools = b.mcp(T, false, &[]).await;
    let older_directory = mcp.tool("sessions_list", json!({})).await.unwrap();
    assert!(has_session(&older_directory, T), "{older_directory}");
    let newer_directory = old_tools.tool("sessions_list", json!({})).await.unwrap();
    assert!(has_session(&newer_directory, S), "{newer_directory}");
    assert!(
        has_session(&newer_directory, paired_child),
        "{newer_directory}"
    );

    mcp.send_message(T, SECRET, "new-to-old", None)
        .await
        .unwrap();
    old_tools
        .send_message(paired_child, REPLY, "old-to-new", None)
        .await
        .unwrap();
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE session_id='{T}'"
        )),
        1
    );
    assert_eq!(
        a.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE session_id='{paired_child}'"
        )),
        1
    );

    assert_eq!(b.authz_count("PRAGMA user_version"), 22);
    let mut old_binary = b.command();
    b.crash_daemon();
    b.binary = a.binary.clone();
    b.start().await;
    assert_eq!(b.authz_count("PRAGMA user_version"), 24);
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM sessions WHERE session_id='{T}'"
        )),
        1
    );
    wait_until(
        "the released wrapper reconnected to the upgraded host",
        10,
        || {
            let status = native::ask_host(&b.runtime.join("host.sock"), json!({"type":"status"}));
            status["sessions"]
                .as_array()
                .is_some_and(|sessions| sessions.iter().any(|session| session["launch"]["id"] == T))
        },
    )
    .await;
    let rejected = old_binary
        .args(["--server", &b.central, "credential", "--runtime-dir"])
        .arg(&b.runtime)
        .arg("identity")
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("newer host (schema 24)"));
    let stale_list = old_tools
        .tool("sessions_list", json!({}))
        .await
        .unwrap_err();
    assert!(
        stale_list.contains("newer host (schema 24)"),
        "{stale_list}"
    );
    let stale_send = old_tools
        .send_message(S, REPLY, "old-tool-after-upgrade", None)
        .await
        .unwrap_err();
    assert!(
        stale_send.contains("newer host (schema 24)"),
        "{stale_send}"
    );

    let mut upgraded_tools = b.mcp(T, false, &[]).await;
    let upgraded_directory = upgraded_tools
        .tool("sessions_list", json!({}))
        .await
        .unwrap();
    assert!(
        has_session(&upgraded_directory, paired_child),
        "{upgraded_directory}"
    );
    upgraded_tools
        .send_message(S, REPLY, "new-tool-after-upgrade", None)
        .await
        .unwrap();
    assert_eq!(
        a.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE session_id='{S}'"
        )),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires PRIVATE_TRANSPORT_CHROME and PRIVATE_TRANSPORT_NODE"]
async fn paired_start_and_end_refuse_direct_and_delegated_browser_authority() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let static_dir = rtc::build_static(&rtc::required_env("PRIVATE_TRANSPORT_NODE"), &root);
    let central = rtc::start_central(&root, &static_dir).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    a.start().await;
    b.start().await;
    a.start_session(S).await;
    let (a_id, b_id) = (a.id(), b.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    let mut mcp = a.mcp(S, false, &[]).await;
    let started = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "start a child for the browser authority checks",
                "idempotency_key": "browser-authority",
                "agent": "claude",
                "machine": b_id,
            }),
        )
        .await
        .unwrap();
    let child = started["session_id"].as_str().unwrap();

    let mut browser = rtc::Browser::launch(
        &rtc::required_env("PRIVATE_TRANSPORT_CHROME"),
        &root.join("chrome"),
        &central.url,
    )
    .await;
    let key: Vec<u8> = rusqlite::Connection::open(b.runtime.join("authz.db"))
        .unwrap()
        .query_row("SELECT public_key FROM host_identity WHERE id=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    rtc::pin_host(&mut browser, &b_id, &URL_SAFE_NO_PAD.encode(key)).await;
    let mut kids = Vec::new();
    for name in ["parent", "browser"] {
        let key = browser
            .run(&format!("return await pt.extraKey({name:?})"))
            .await;
        b.cli(&[
            "credential",
            "add",
            "--kind",
            "owner",
            "--alg",
            "es256",
            "--public-key",
            key["public"].as_str().unwrap(),
            "--label",
            name,
            "--grant",
            "session.start",
            "--grant",
            "session.write",
        ]);
        kids.push(key["kid"].as_str().unwrap().to_owned());
    }
    let dlg = "00112233445566778899aabbccddeeff";
    b.authz_sql(&format!(
        "UPDATE credentials SET auth='passkey' WHERE cred_id='{parent}';
         INSERT INTO delegations(dlg_id,parent_cred,browser_kid,browser_pub,alg,caps,issued_at,not_after)
         SELECT '{dlg}','{parent}',cred_id,public_key,alg,'session.start,session.write',unixepoch(),unixepoch()+600
         FROM credentials WHERE cred_id='{browser}';",
        parent=kids[0], browser=kids[1],
    ));
    let new_child = uuid::Uuid::new_v4().to_string();
    for delegation in ["null".to_owned(), format!("{dlg:?}")] {
        assert_eq!(
            browser
                .run(&format!(
                    "pt.channels.paired = await pt.channel.openPrivateChannel({{
                    host:pt.host,key:pt.keys.browser,dlg:{delegation}
                }}); return true"
                ))
                .await,
            true
        );
        let start = rtc::operate(
            &mut browser,
            "paired",
            "agent.paired.start",
            &new_child,
            &json!({"session": new_child, "source": S, "source_host": a_id,
                    "agent": "claude", "brief": "refuse the browser", "idem": "browser-attempt"}),
        )
        .await;
        let end = rtc::operate(
            &mut browser,
            "paired",
            "agent.paired.end",
            child,
            &json!({"session": child, "source": S, "source_host": a_id}),
        )
        .await;
        for outcome in [start, end] {
            assert_eq!(rtc::status(&outcome), "refused", "{outcome}");
            assert!(
                outcome["detail"]
                    .as_str()
                    .unwrap()
                    .contains("only a currently paired machine"),
                "{outcome}"
            );
        }
        rtc::close_channel(&mut browser, "paired").await;
    }
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts"),
        1
    );
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM op_journal WHERE cap='session.write'"),
        0
    );
    assert!(!b.stubs.join(format!("claude.done.{child}")).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_agent_messages_cross_only_the_private_channel_and_are_typed_once() {
    journey(Mode::Direct, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs NATIVE_AGENT_TURNSERVER (a coturn turnserver binary)"]
async fn forced_turn_agent_messages_cross_only_the_private_channel_and_are_typed_once() {
    let turnserver = rtc::required_env("NATIVE_AGENT_TURNSERVER");
    let temp = tempfile::tempdir().unwrap();
    let port = free_udp_port();
    let turn = Turn::start(&turnserver, temp.path(), port).await;
    journey(Mode::Turn { port }, Some(&turn)).await;
    let log = std::fs::read_to_string(&turn.log).unwrap_or_default();
    println!(
        "COTURN allocations: {}",
        log.lines()
            .filter(|l| l.contains("ALLOCATE") || l.contains("allocation"))
            .count()
    );
    assert!(
        log.contains("ALLOCATE") && log.contains("success"),
        "coturn never granted the native client an allocation:\n{log}"
    );
}

fn occurrences(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

async fn journey(mode: Mode, _turn: Option<&Turn>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let sender_transport = match mode {
        // No candidate addresses configured: the native client finds its own.
        Mode::Direct => json!({}),
        Mode::Turn { port } => json!({
            "ice_servers": [{
                "urls": [format!("turn:127.0.0.1:{port}?transport=udp")],
                "username": TURN_USER,
                "credential": TURN_PASS,
            }],
            "ice_transport_policy": "relay",
        }),
    };
    let expected_kind = match mode {
        Mode::Direct => "host",
        Mode::Turn { .. } => "relay",
    };
    let loopback = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, sender_transport);
    let mut b = NativeHost::new(&root.join("b"), &central.url, loopback.clone());
    let mut c = NativeHost::new(&root.join("c"), &central.url, loopback);
    a.start().await;
    b.start().await;
    c.start().await;
    a.start_session(S).await;
    b.start_session(T).await;
    b.start_session(U).await;
    let (a_id, b_id, c_id) = (a.id(), b.id(), c.id());

    // Explicit LOCAL approvals, both directions, from each host's own CLI.
    let (a_public, _a_kid) = a.agent_key();
    let a_on_b = b.approve_agent(&a_public, &[T, U]);
    // C (the impostor) would accept A as well: only the pinned key tells them apart.
    c.approve_agent(&a_public, &[T]);
    let link = format!("{}/private/{T}?host={b_id}", central.url);
    a.pair_peer(&b.descriptor(), &link);
    // Neither a conflicting host nor a second host may replace the pin.
    for bad in [link.replace(&b_id, &c_id), format!("{link}&host={c_id}")] {
        let output = a
            .command()
            .arg("credential")
            .arg("--runtime-dir")
            .arg(&a.runtime)
            .args([
                "pair-peer",
                "--host",
                &b.descriptor(),
                "--session",
                &bad,
                "--label",
                "wrong",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("matching the verified descriptor")
        );
    }
    a.pair_peer(&b.descriptor(), U);
    let (b_public, _) = b.agent_key();
    b.pair_peer(&a.descriptor(), S);

    let evidence_a = root.join("evidence-a.jsonl");
    let drop_dir = root.join("drop-a");
    std::fs::create_dir_all(&drop_dir).unwrap();
    let sender_env = [
        ("CONVERSATIONS_TEST_PEER_EVIDENCE", evidence_a.as_path()),
        ("CONVERSATIONS_TEST_PEER_DROP_REPLY", drop_dir.as_path()),
    ];
    let mut sender = a.mcp(S, false, &sender_env).await;
    let mut receiver = b.mcp(T, true, &[]).await;
    let u_delivery = b.mcp(U, true, &[]).await;

    // A private sender with only explicit session pins has no central row or
    // paired machine. Discovery must still return its locally trusted routes.
    let listed = sender.tool("sessions_list", json!({})).await.unwrap();
    let rows = listed["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for id in [T, U] {
        let row = rows.iter().find(|r| r["session_id"] == id).unwrap();
        assert_eq!(row["pinned_peer"], true);
        assert_eq!(row["title"], "peer");
        assert!(row.get("connected").is_none());
    }

    a.cli(&["credential", "unpair-peer", "--session", U]);
    let remaining = sender.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(remaining["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["sessions"][0]["session_id"], T);
    a.pair_peer(&b.descriptor(), U);

    // Enabling replies makes S guest-writable. Do not expose pins to guests.
    a.approve_agent(&b_public, &[S]);
    let hidden = sender.tool("sessions_list", json!({})).await.unwrap_err();
    assert!(hidden.contains("No same-host session"), "{hidden}");

    // 1. A real send from S's agent: queued by B after its own checks, then
    //    typed into T's terminal exactly once by guarded delivery.
    let text = format!("please review {SECRET}");
    let sent = sender
        .send_message(T, &text, "k1", None)
        .await
        .unwrap_or_else(|e| {
            panic!(
                "send failed: {e}\nrelay: {}\nA: {}\nB: {}",
                central.recorded.relay_log(),
                a.log(),
                b.log()
            )
        });
    assert_eq!(sent["status"], "queued", "{sent}");
    let id = sent["id"].as_str().unwrap().to_owned();
    wait_until("the message typed into T", 90, || {
        b.stdin_of(T).contains(SECRET)
    })
    .await;

    // Privacy first: central relayed only signaling.
    let leaks: Vec<String> = [SECRET, &a.work.display().to_string()]
        .iter()
        .flat_map(|needle| central.recorded.containing(needle))
        .collect();
    assert!(
        leaks.is_empty(),
        "central saw the private message or the source working directory: {leaks:?}"
    );
    assert_eq!(
        central.recorded.relay_requests(&b_id, "signed_op"),
        0,
        "an agent operation went through the relay in the clear"
    );

    // 2. The same idempotency key resends the same stored bytes: same id, no
    //    second message.
    let again = sender.send_message(T, &text, "k1", None).await.unwrap();
    assert_eq!(again["id"], id.as_str(), "{again}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(occurrences(&b.stdin_of(T), SECRET), 1);

    // 3. T replies. The reply's admission on A acknowledges the original on B
    //    in the same transaction, and S's status check (a fresh signed question
    //    on a new private channel) reports it.
    let reply = receiver
        .send_message(S, &format!("done {REPLY}"), "r1", Some(&id))
        .await
        .unwrap_or_else(|e| panic!("reply failed: {e}"));
    assert_eq!(reply["status"], "queued", "{reply}");
    let status = sender.status(&id).await.unwrap();
    assert_eq!(status["status"], "acknowledged", "{status}");
    assert_eq!(status["stale"], false, "{status}");
    let inbox = sender.receive(&[]).await.unwrap();
    let got = &inbox["messages"][0];
    assert!(
        got["text"].as_str().unwrap_or("").contains(REPLY),
        "{inbox}"
    );
    assert_eq!(got["sender_session_id"], T, "{inbox}");

    // 4. Lost answer: B admits and executes, the sender never sees B's signed
    //    reply. The outcome is uncertain, never success; B's effect is observed
    //    independently, and a retry with the same key types nothing new.
    std::fs::write(drop_dir.join("drop"), b"once").unwrap();
    let lost_text = format!("second {LOST}");
    let lost = sender.send_message(T, &lost_text, "k2", None).await;
    let error = lost.expect_err("a dropped answer must not read as success");
    assert!(error.contains("no signed answer"), "{error}");
    assert!(!drop_dir.join("drop").exists(), "the drop hook never fired");
    wait_until("the lost-answer message typed into T", 90, || {
        b.stdin_of(T).contains(LOST)
    })
    .await;
    // The sending agent's MCP restarts before the retry: the retry comes from
    // the durable send row, so B holds exactly the operation it already ran.
    sender.close().await;
    let mut sender = a.mcp(S, false, &sender_env).await;
    let retried = sender
        .send_message(T, &lost_text, "k2", None)
        .await
        .unwrap();
    assert!(
        ["queued", "received", "acknowledged"].contains(&retried["status"].as_str().unwrap()),
        "{retried}"
    );
    let lost_id = retried["id"].as_str().unwrap().to_owned();
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE message_id = '{lost_id}' AND text LIKE '%{LOST}%'"
        )),
        1,
        "the retry after a sender restart is not the operation B ran"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(occurrences(&b.stdin_of(T), LOST), 1);

    // The daemon test retries_reuse_the_stored_envelope_but_expiry_requires_explicit_status_or_a_new_key
    // covers expiry and status recovery using the test clock.

    // 5. B's owner removes ONE session grant (the key stays trusted): U was
    //    reachable, now B signs a refusal for it, nothing more is typed into U,
    //    and T, still granted, keeps working (steps 6-9).
    let granted = sender
        .send_message(U, &format!("for u {GRANTED}"), "k9", None)
        .await
        .unwrap_or_else(|e| panic!("the granted session failed: {e}"));
    assert_eq!(granted["status"], "queued", "{granted}");
    wait_until("the granted message typed into U", 90, || {
        b.stdin_of(U).contains(GRANTED)
    })
    .await;
    b.authz_sql(&format!(
        "UPDATE grants SET revoked_at = strftime('%s','now') \
         WHERE cred_id = '{a_on_b}' AND session_id = '{U}'"
    ));
    let refused = sender
        .send_message(U, &format!("not for you {UNGRANTED}"), "k3", None)
        .await
        .expect_err("an ungranted session must refuse");
    assert!(refused.contains("refused"), "{refused}");
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE text LIKE '%{UNGRANTED}%'"
        )),
        0,
        "an ungranted message was admitted"
    );
    u_delivery.close().await;

    // 6. Central rewrites the host's answer SDP: the signed answer no longer
    //    matches, so no channel opens and nothing is sent or typed.
    *central.hostile.answer.lock().unwrap() = Some(Box::new(|value: &mut Value| {
        if value["type"] == "peer_answer" {
            let sdp = value["sdp"].as_str().unwrap_or("").to_owned();
            value["sdp"] = json!(sdp.replacen("a=", "a=x-tampered:1\r\na=", 1));
        }
    }));
    let tampered = sender
        .send_message(T, &format!("x {TAMPERED}"), "k4", None)
        .await;
    *central.hostile.answer.lock().unwrap() = None;
    assert!(tampered.is_err(), "a tampered answer was accepted");

    // 7. Central routes B's signaling to C, which signs with its own key: the
    //    PINNED key from the local pairing refuses it.
    *central.hostile.reroute_peer.lock().unwrap() = Some((b_id.clone(), c_id.clone()));
    let stolen = sender
        .send_message(T, &format!("x {STOLEN}"), "k5", None)
        .await;
    *central.hostile.reroute_peer.lock().unwrap() = None;
    assert!(stolen.is_err(), "an impostor host was accepted");
    assert_eq!(
        c.authz_count("SELECT COUNT(*) FROM agent_inbox"),
        0,
        "the impostor received a message"
    );

    // 8. B's owner revokes A's agent key: B refuses the handshake itself. That
    //    refusal is unsigned, so the sender reports no signed answer rather
    //    than an outcome; B's inbox shows nothing was admitted. B's own sending
    //    to A is unaffected.
    b.revoke(&a_on_b);
    let revoked = sender
        .send_message(T, &format!("x {REVOKED}"), "k6", None)
        .await
        .expect_err("a revoked key must be refused");
    assert!(revoked.contains("no signed answer"), "{revoked}");
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM agent_inbox WHERE text LIKE '%{REVOKED}%'"
        )),
        0,
        "a revoked key was admitted"
    );
    let still = receiver
        .send_message(S, "still here", "r2", None)
        .await
        .unwrap_or_else(|e| panic!("the unaffected direction failed: {e}"));
    assert_eq!(still["status"], "queued", "{still}");

    // 9. Recipient host offline: T's reply to S finds no signed answer and
    //    stays unconfirmed (truthfully, not "absent" or "queued"). Once A is
    //    back, the same key admits it exactly once, from the stored bytes.
    let _ = a_id;
    a.stop().await;
    let late_text = format!("later {LATE}");
    let offline = receiver
        .send_message(S, &late_text, "r3", None)
        .await
        .expect_err("an offline recipient cannot confirm anything");
    assert!(offline.contains("no signed answer"), "{offline}");
    a.start().await;
    let late = receiver
        .send_message(S, &late_text, "r3", None)
        .await
        .unwrap_or_else(|e| panic!("retry after restart failed: {e}"));
    assert_eq!(late["status"], "queued", "{late}");
    let held = a.authz_count(&format!(
        "SELECT COUNT(*) FROM agent_inbox WHERE text LIKE '%{LATE}%'"
    ));
    assert_eq!(held, 1, "the retried message was not admitted exactly once");
    // ...and S's restarted agent has it typed into its terminal exactly once.
    a.restart_session(S).await;
    let s_delivery = a.mcp(S, true, &[]).await;
    wait_until("the late message typed into S", 90, || {
        a.stdin_of(S).contains(LATE)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(occurrences(&a.stdin_of(S), LATE), 1);
    s_delivery.close().await;

    for needle in [
        SECRET, REPLY, LOST, GRANTED, UNGRANTED, TAMPERED, STOLEN, REVOKED, LATE,
    ] {
        let leaks = central.recorded.containing(needle);
        assert!(leaks.is_empty(), "central saw {needle}: {leaks:?}");
        assert!(
            !rtc::exposes(&central.stored(), needle),
            "central stored {needle}"
        );
    }
    for needle in [TAMPERED, STOLEN, REVOKED] {
        assert!(!b.stdin_of(T).contains(needle), "{needle} was typed");
    }
    assert!(
        !b.stdin_of(U).contains(UNGRANTED),
        "an ungranted message was typed"
    );
    assert_eq!(occurrences(&b.stdin_of(U), GRANTED), 1);

    // Evidence from the native client's own transport, not configuration.
    let lines = evidence(&evidence_a);
    println!(
        "EVIDENCE {}",
        json!({"mode": expected_kind, "pairs": lines})
    );
    assert!(!lines.is_empty(), "the native client recorded no channel");
    assert!(
        lines.iter().all(|l| l["local_kind"] == expected_kind),
        "{lines:?}"
    );
    sender.close().await;
    receiver.close().await;
}

// ----------------------------------------------------- paired-start Stage 2 --

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_paired_end_checks_guest_authority_during_delivery_and_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    let delivery_barrier = root.join("end-delivery");
    std::fs::create_dir(&delivery_barrier).unwrap();
    a.start().await;
    b.start_with_env(&[(
        "CONVERSATIONS_TEST_BEFORE_PAIRED_END_DELIVERY",
        &delivery_barrier,
    )])
    .await;
    let (a_id, b_id) = (a.id(), b.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    a.start_session(S).await;
    let mut mcp = a.mcp(S, false, &[]).await;
    let launched = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "keep running until an authorized end",
                "idempotency_key": "end-delivery-fixture",
                "agent": "claude",
                "machine": b_id,
            }),
        )
        .await
        .unwrap();
    let child = launched["session_id"].as_str().unwrap().to_owned();
    let pid_file = b.stubs.join(format!("claude.pid.{child}"));
    wait_until("the paired child started", 10, || pid_file.exists()).await;
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let child_alive = || {
        std::process::Command::new("/bin/ps")
            .args(["-p", pid.trim(), "-o", "pid="])
            .output()
            .unwrap()
            .status
            .success()
    };
    let grant_guest = format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES('guestcred','agent','ed25519',x'deadbeef','guest','session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{child}','session.write',0,NULL);"
    );
    let remove_guest = "DELETE FROM grants WHERE cred_id='guestcred'; DELETE FROM credentials WHERE cred_id='guestcred';";
    let hold = delivery_barrier.join("hold");
    let ready = delivery_barrier.join("ready");
    std::fs::write(&hold, b"hold").unwrap();
    let (queued_end, ()) = tokio::join!(
        mcp.tool("sessions_end", json!({"session_id": child})),
        async {
            wait_until("the paired End is queued for the wrapper", 8, || {
                ready.exists()
            })
            .await;
            b.authz_sql(&grant_guest);
            std::fs::remove_file(&ready).unwrap();
            std::fs::remove_file(&hold).unwrap();
        }
    );
    assert!(queued_end
        .unwrap_err()
        .contains("paired End refused at delivery"));
    assert!(
        child_alive(),
        "the queued End reached a guest-writable child"
    );
    assert_eq!(b.authz_count("SELECT COUNT(*) FROM op_journal WHERE state='failed' AND result='paired_end_refused_at_delivery'"), 1);
    b.authz_sql(remove_guest);

    std::fs::write(&hold, b"hold").unwrap();
    let (lost_end, ()) = tokio::join!(
        mcp.tool("sessions_end", json!({"session_id": child})),
        async {
            wait_until("the paired End is queued before restart", 8, || {
                ready.exists()
            })
            .await;
            b.crash_daemon();
            b.authz_sql(&grant_guest);
            std::fs::remove_file(&ready).unwrap();
            std::fs::remove_file(&hold).unwrap();
            b.start().await;
            wait_until("the reconnected wrapper refused its pending End", 10, || {
                b.authz_count("SELECT COUNT(*) FROM op_journal WHERE state='failed' AND result='paired_end_refused_at_delivery'") == 2
            }).await;
        }
    );
    assert!(lost_end.is_err());
    assert!(child_alive(), "restart replay ended a guest-writable child");
    b.authz_sql(remove_guest);

    let ended = mcp
        .tool("sessions_end", json!({"session_id": child}))
        .await
        .unwrap();
    assert_eq!(ended["status"], "ending");
    wait_until("the authorized End stopped the child", 10, || {
        !child_alive()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_cmux_workspace_request_checks_current_pairing() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    let barrier = root.join("create");
    std::fs::create_dir(&barrier).unwrap();
    let socket = root.join("c.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let cmux = b.stubs.join("cmux");
    std::fs::write(
        &cmux,
        r#"#!/bin/sh
case "$*" in
"--json --id-format uuids tree --all")
    echo '{"windows":[{"id":"window","workspaces":[{"id":"host-workspace"}]}]}' ;;
"rpc workspace.create "*)
    touch "${0%/*}/create-via-helper"
    echo '{"workspace_id":"unexpected"}' ;;
*) echo '{}' ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cmux, std::fs::Permissions::from_mode(0o700)).unwrap();
    a.start().await;
    b.start_with_backend(
        "cmux",
        &[
            ("CONVERSATIONS_TEST_BEFORE_PAIRED_CMUX_CREATE", &barrier),
            ("CMUX_SOCKET_PATH", &socket),
            ("CMUX_WORKSPACE_ID", std::path::Path::new("host-workspace")),
        ],
    )
    .await;
    let (a_id, b_id) = (a.id(), b.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    a.start_session(S).await;
    let mut mcp = a.mcp(S, false, &[]).await;
    let hold = barrier.join("hold");
    let ready = barrier.join("ready");
    std::fs::write(&hold, b"hold").unwrap();
    let (result, request) = tokio::join!(
        mcp.tool(
            "sessions_handoff",
            json!({
                "brief": "a workspace awaiting permission",
                "idempotency_key": "guard-cmux-create",
                "agent": "claude",
                "machine": b_id,
            })
        ),
        async {
            wait_until(
                "cmux socket connected before the workspace request",
                8,
                || ready.exists(),
            )
            .await;
            // Local cutover with no peer notification, so the source still writes normally.
            b.authz_sql(&format!(
                "UPDATE paired_machines SET unpaired_at=unixepoch() WHERE host_id='{a_id}'"
            ));
            std::fs::remove_file(&hold).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut request = String::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(7),
                BufReader::new(stream).read_line(&mut request),
            )
            .await
            .unwrap()
            .unwrap();
            request
        }
    );
    assert!(
        request.is_empty(),
        "cmux received a workspace creation request after revocation"
    );
    assert!(!b.stubs.join("create-via-helper").exists());
    assert!(result
        .unwrap_err()
        .contains("paired authority changed before the effect"));
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts WHERE state='started'"),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_paired_start_reply_is_withheld_after_target_unpair() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    let barrier = root.join("release");
    std::fs::create_dir(&barrier).unwrap();
    a.start().await;
    b.start_with_env(&[("CONVERSATIONS_TEST_DELIVERY_BARRIER", &barrier)])
        .await;
    let (a_id, b_id) = (a.id(), b.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    a.start_session(S).await;
    let mut mcp = a.mcp(S, false, &[]).await;
    let hold = barrier.join("hold");
    std::fs::write(&hold, b"hold").unwrap();
    let (result, ()) = tokio::join!(
        mcp.tool(
            "sessions_handoff",
            json!({
                "brief": "the result needs a current pairing",
                "idempotency_key": "first-reply",
                "agent": "claude",
                "machine": b_id,
            })
        ),
        async {
            wait_until("the first paired start reply is prepared", 8, || {
                barrier.join("held").exists()
            })
            .await;
            assert_eq!(b.authz_count("SELECT COUNT(*) FROM paired_session_starts WHERE idem='first-reply' AND state='started'"), 1);
            b.authz_sql(&format!(
                "UPDATE paired_machines SET unpaired_at=unixepoch() WHERE host_id='{a_id}'"
            ));
            std::fs::remove_file(&hold).unwrap();
            std::fs::write(barrier.join("release"), b"release").unwrap();
        }
    );
    assert!(
        result.is_err(),
        "the first execution outcome crossed the revoked pairing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_replay_and_expired_lookup_require_pairing_at_reply_release() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    let barrier = root.join("release");
    let markers = root.join("sender");
    for dir in [&barrier, &markers] {
        std::fs::create_dir(dir).unwrap();
    }
    let short = markers.join("short");
    a.start().await;
    b.start_with_env(&[("CONVERSATIONS_TEST_DELIVERY_BARRIER", &barrier)])
        .await;
    let (a_id, b_id) = (a.id(), b.id());
    let (public, a_key) = a.agent_key();
    b.cli(&[
        "credential",
        "add",
        "--kind",
        "owner",
        "--alg",
        "ed25519",
        "--public-key",
        &public,
        "--label",
        "independent capability",
        "--grant",
        "session.start",
    ]);
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    a.start_session(S).await;
    let mut mcp = a
        .mcp(
            S,
            false,
            &[
                ("CONVERSATIONS_TEST_PEER_DROP_REPLY", &markers),
                ("CONVERSATIONS_TEST_SHORT_PAIRED_START", &short),
            ],
        )
        .await;
    for (key, expired, preflight) in [
        ("guard-duplicate-reply", false, false),
        ("guard-expired-started", true, false),
        ("guard-expired-failed", true, true),
    ] {
        if expired {
            std::fs::write(&short, b"short").unwrap();
        }
        let mut request = json!({
            "brief": "reconcile without a second start",
            "idempotency_key": key,
            "agent": "claude",
            "machine": b_id,
        });
        if preflight {
            request["cwd"] = json!(b.root.join("missing"));
        }
        let drop = markers.join("drop");
        std::fs::write(&drop, b"drop").unwrap();
        assert!(mcp
            .tool("sessions_handoff", request.clone())
            .await
            .unwrap_err()
            .contains("no signed answer"));
        assert!(!drop.exists());
        if expired {
            std::fs::remove_file(&short).unwrap();
            let expiry: i64 = rusqlite::Connection::open(a.runtime.join("authz.db"))
                .unwrap()
                .query_row(
                    "SELECT exp FROM paired_start_sends WHERE source_session=?1 AND idem=?2",
                    [S, key],
                    |row| row.get(0),
                )
                .unwrap();
            wait_until("the original start expired", 10, || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64
                    > expiry
            })
            .await;
        }
        let hold = barrier.join("hold");
        std::fs::write(&hold, b"hold").unwrap();
        let (result, ()) = tokio::join!(mcp.tool("sessions_handoff", request), async {
            wait_until("the saved outcome is prepared", 8, || {
                barrier.join("held").exists()
            })
            .await;
            b.authz_sql(&format!(
                "UPDATE paired_machines SET unpaired_at=unixepoch() WHERE host_id='{a_id}'"
            ));
            assert_eq!(b.authz_count(&format!("SELECT COUNT(*) FROM grants WHERE cred_id='{a_key}' AND cap='session.start' AND revoked_at IS NULL")), 1);
            std::fs::remove_file(&hold).unwrap();
            std::fs::write(barrier.join("release"), b"release").unwrap();
        });
        assert!(
            result.unwrap_err().contains("no signed answer"),
            "{key}: an outcome crossed the withdrawn pairing"
        );
        b.authz_sql(&format!(
            "UPDATE paired_machines SET unpaired_at=NULL WHERE host_id='{a_id}'"
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_paired_wrapper_settles_after_timeout_and_model_plugin_after_restart() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    let barrier = root.join("register");
    std::fs::create_dir(&barrier).unwrap();
    let hold = barrier.join("hold");
    let ready = barrier.join("ready");
    let opencode = b.stubs.join("opencode");
    std::fs::write(
        &opencode,
        r#"#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
if '--version' in sys.argv:
    print('2.0.0')
    sys.exit(0)
if sys.argv[1:2] in (['db'], ['debug']) or 'CONVERSATIONS_WRAPPED' not in os.environ:
    sys.exit(1)
root = Path(__file__).parent
(root / 'opencode-argv').write_text(json.dumps(sys.argv[1:]))
session = os.environ['CONVERSATIONS_WRAPPED']
launch_dir = Path(os.environ['CONVERSATIONS_HOST_DIR']) / 'opencode' / session
(launch_dir / 'report.json').write_text(json.dumps({'launchID': session, 'nativeID': 'ses_fixture'}))
(root / 'opencode-running').write_text('running')
while root.exists() and not (root / 'stop').exists():
    time.sleep(0.05)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&opencode, std::fs::Permissions::from_mode(0o700)).unwrap();
    a.start().await;
    b.start_with_env(&[("CONVERSATIONS_TEST_BEFORE_PAIRED_REGISTER", &barrier)])
        .await;
    let (a_id, b_id) = (a.id(), b.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    a.start_session(S).await;
    let mut mcp = a.mcp(S, false, &[]).await;
    let default_settings = std::fs::read(&b.settings).unwrap();
    let mut adk_settings: Value = serde_json::from_slice(&default_settings).unwrap();
    adk_settings["launch"] = json!({"default_launcher": "adk"});
    std::fs::write(&b.settings, adk_settings.to_string()).unwrap();
    let adk = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "explicit target directory",
                "idempotency_key": "explicit-adk",
                "agent": "opencode",
                "cwd": b.work,
                "machine": b_id,
            }),
        )
        .await
        .unwrap_err();
    assert!(adk.contains("omit cwd"), "{adk}");
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts"),
        0
    );

    adk_settings["launch"] = json!({"default_launcher": "opencode"});
    std::fs::write(&b.settings, adk_settings.to_string()).unwrap();

    for (key, agent, model) in [
        ("late-wrapper", "claude", "sonnet"),
        ("late-plugin", "opencode", "vendor/model"),
    ] {
        let request = json!({
            "brief": "recover the original child",
            "idempotency_key": key,
            "agent": agent,
            "machine": b_id,
            "model": model,
        });
        std::fs::write(&hold, b"hold").unwrap();
        let first = mcp
            .tool("sessions_handoff", request.clone())
            .await
            .unwrap_err();
        assert!(first.contains("uncertain"), "{key}: {first}\n{}", b.log());
        wait_until("wrapper reached its registration barrier", 8, || {
            ready.exists()
        })
        .await;
        let child: String = rusqlite::Connection::open(b.runtime.join("authz.db")).unwrap()
            .query_row("SELECT child_session_id FROM paired_session_starts WHERE idem=?1 AND state='pending'",
                [key], |row| row.get(0)).unwrap();
        assert_eq!(
            b.authz_count(&format!(
                "SELECT COUNT(*) FROM op_journal WHERE session_id='{child}' AND state='uncertain'"
            )),
            1
        );
        if agent == "opencode" {
            b.crash_daemon();
            b.start().await;
        }
        std::fs::remove_file(&ready).unwrap();
        std::fs::remove_file(&hold).unwrap();
        if agent == "opencode" {
            wait_until("OpenCode reached its plugin fixture", 8, || {
                b.stubs.join("opencode-running").exists()
            })
            .await;
            let early_end = mcp
                .tool("sessions_end", json!({"session_id": child}))
                .await
                .unwrap_err();
            assert!(
                early_end.contains("did not start the session"),
                "{early_end}"
            );
            assert_eq!(b.authz_count("SELECT COUNT(*) FROM paired_session_starts WHERE idem='late-plugin' AND state='pending'"), 1);
            let model_value: String = rusqlite::Connection::open(b.runtime.join("authz.db"))
                .unwrap()
                .query_row(
                    "SELECT handoff_model FROM sessions WHERE session_id=?1",
                    [&child],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&model_value).unwrap()["model"],
                model
            );
            let launch_dir = b.runtime.join("opencode").join(&child);
            std::fs::write(launch_dir.join("handoff.claim"), b"fixture").unwrap();
            let result = launch_dir.join("result.new");
            std::fs::write(&result, br#"{"ok":true}"#).unwrap();
            std::fs::rename(result, launch_dir.join("handoff-result.json")).unwrap();
        }
        wait_until("registration settled the journal together with provenance", 8, || {
            b.authz_count(&format!("SELECT COUNT(*) FROM paired_session_starts p JOIN op_journal j ON j.session_id=p.child_session_id
                WHERE p.child_session_id='{child}' AND p.state='started' AND j.state='done'")) == 1
        }).await;
        let recovered = mcp.tool("sessions_handoff", request).await.unwrap();
        assert_eq!(recovered["session_id"], child);
        let resume = if agent == "opencode" {
            "ses_fixture"
        } else {
            &child
        };
        wait_until("the wrapper published a native resume identity", 8, || {
            b.authz_count(&format!(
                "SELECT COUNT(*) FROM sessions WHERE session_id='{child}' AND resume_id='{resume}'"
            )) == 1
        })
        .await;
        let ended = mcp
            .tool("sessions_end", json!({"session_id": child}))
            .await
            .unwrap();
        assert_eq!(ended["status"], "ending");
        let args_path = if agent == "opencode" {
            b.stubs.join("opencode-argv")
        } else {
            b.stubs.join(format!("claude.argv.{child}"))
        };
        std::fs::remove_file(&args_path).unwrap();
        let reopened = native::ask_host(
            &b.runtime.join("host.sock"),
            json!({
                "type": "local_action", "action": {"type": "reopen", "session": child},
            }),
        );
        assert_eq!(reopened["type"], "started", "{reopened}");
        wait_until("the reopened agent received its argv", 8, || {
            args_path.exists()
        })
        .await;
        let argv: Vec<String> = serde_json::from_slice(&std::fs::read(args_path).unwrap()).unwrap();
        if agent == "opencode" {
            assert!(
                argv.windows(2).any(|pair| pair == ["--session", resume]),
                "{argv:?}"
            );
        } else {
            assert!(
                argv.windows(2).any(|pair| pair == ["--model", model]),
                "{argv:?}"
            );
        }
        let ended = native::ask_host(
            &b.runtime.join("host.sock"),
            json!({
                "type": "local_action", "action": {"type": "end", "session": child},
            }),
        );
        assert_eq!(ended["type"], "started", "{ended}");
    }
}

/// End-to-end real-host test that a paired-machine handoff starts a session on
/// the paired target, honours idempotency, expands `~`, uses the target's
/// default cwd when none is given, lists candidates for an ambiguous label,
/// refuses a start after unpairing on the target and a start from a
/// guest-writable source, and that the local (no-machine) handoff still works
/// unchanged. Covers the Stage 2 behaviour set from the brief.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_machine_handoff_starts_sessions_on_the_target_and_respects_pairing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport);
    a.start().await;
    let admitted_barrier = root.join("admitted");
    std::fs::create_dir(&admitted_barrier).unwrap();
    b.start_with_env(&[(
        "CONVERSATIONS_TEST_AFTER_PAIRED_ADMISSION",
        &admitted_barrier,
    )])
    .await;
    a.start_session(S).await;
    let (a_id, b_id) = (a.id(), b.id());
    let (a_key, _) = a.agent_key();
    b.cli(&[
        "credential",
        "add",
        "--kind",
        "owner",
        "--alg",
        "ed25519",
        "--public-key",
        &a_key,
        "--label",
        "independent start grant",
        "--grant",
        "session.start",
    ]);
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);

    // Discover the paired machine to get its label + fingerprint as the agent
    // would see it. Use that label for the handoff.
    let markers = root.join("paired-reply-markers");
    std::fs::create_dir(&markers).unwrap();
    let short_lifetime = markers.join("short");
    let sender_env = [
        ("CONVERSATIONS_TEST_PEER_DROP_REPLY", markers.as_path()),
        (
            "CONVERSATIONS_TEST_SHORT_PAIRED_START",
            short_lifetime.as_path(),
        ),
    ];
    let mut mcp = a.mcp(S, false, &sender_env).await;
    let listed = mcp.tool("sessions_list", json!({})).await.unwrap();
    let machine_label = listed["reachable_machines"][0]["label"]
        .as_str()
        .expect("reachable machine has a label")
        .to_owned();

    // 1. Paired start: request a session on B with an explicit cwd on B.
    let explicit = b.root.join("different-project");
    std::fs::create_dir(&explicit).unwrap();
    let cwd_on_b = explicit.display().to_string();
    let brief = "write a poem\nKeep  spaces, \"quotes\", and 🪶.\n";
    let paired = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": brief,
                "idempotency_key": "paired-1",
                "agent": "claude",
                "machine": machine_label,
                "cwd": &cwd_on_b,
            }),
        )
        .await
        .unwrap_or_else(|e| {
            panic!(
                "paired start failed: {e}\nrelay: {}\nA: {}\nB: {}",
                central.recorded.relay_log(),
                a.log(),
                b.log()
            )
        });
    assert_eq!(paired["status"], "started", "{paired}");
    assert_eq!(paired["machine"], machine_label);
    let child = paired["session_id"].as_str().expect("child id").to_owned();
    assert_eq!(
        paired["session_url"],
        format!("{}/private/{}?host={}", central.url, child, b_id)
    );
    // The signed child UUID is recorded on the target and bound to this source.
    let recorded_child: String = rusqlite::Connection::open_with_flags(
        b.runtime.join("authz.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT child_session_id FROM paired_session_starts WHERE source_host=?1 AND source_session=?2 AND idem=?3",
        [&a_id, S, "paired-1"],
        |r| r.get(0),
    )
    .unwrap();
    assert_eq!(recorded_child, child);
    // The child session is live on B as a signed-start row, with its paired
    // lineage attached via paired_session_starts (above).
    let origin: String = rusqlite::Connection::open_with_flags(
        b.runtime.join("authz.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT origin FROM sessions WHERE session_id=?1",
        [&child],
        |r| r.get(0),
    )
    .unwrap();
    assert_eq!(origin, "signed_start");
    let recorded_cwd: String = rusqlite::Connection::open(b.runtime.join("authz.db"))
        .unwrap()
        .query_row(
            "SELECT cwd FROM sessions WHERE session_id=?1",
            [&child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(recorded_cwd).unwrap(),
        std::fs::canonicalize(&explicit).unwrap()
    );
    let argv_path = b.stubs.join(format!("claude.argv.{child}"));
    wait_until("the paired launch received its brief", 10, || {
        argv_path.exists()
    })
    .await;
    let argv: Vec<String> = serde_json::from_slice(&std::fs::read(argv_path).unwrap()).unwrap();
    let prompt = argv.windows(2).find(|args| args[0] == "--").unwrap()[1].as_str();
    assert_eq!(
        prompt.split_once("\n\n").unwrap().1.as_bytes(),
        brief.as_bytes()
    );
    // 2b. Replayed by idempotency key: the same child is returned, nothing starts twice.
    let replay = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": brief,
                "idempotency_key": "paired-1",
                "agent": "claude",
                "machine": machine_label,
                "cwd": &cwd_on_b,
            }),
        )
        .await
        .unwrap();
    assert_eq!(replay["session_id"], child, "{replay}");

    let starts_on_b: i64 = rusqlite::Connection::open_with_flags(
        b.runtime.join("authz.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row("SELECT COUNT(*) FROM paired_session_starts", [], |r| {
        r.get(0)
    })
    .unwrap();
    assert_eq!(starts_on_b, 1, "a replayed key must not reserve another");

    for (key, expire_envelope, preflight_failure) in [
        ("lost-live", false, false),
        ("lost-expired", true, false),
        ("lost-expired-before-claim", true, true),
    ] {
        if expire_envelope {
            std::fs::write(&short_lifetime, b"short").unwrap();
        }
        let mut request = json!({
            "brief": "recover this child",
            "idempotency_key": key,
            "agent": "claude",
            "machine": machine_label,
        });
        if preflight_failure {
            request["cwd"] = json!(b.root.join("absent-project"));
        }
        let marker = markers.join("drop");
        std::fs::write(&marker, b"once").unwrap();
        let error = mcp
            .tool("sessions_handoff", request.clone())
            .await
            .unwrap_err();
        assert!(error.contains("no signed answer"), "{error}");
        assert!(!marker.exists(), "the verified reply was not dropped");
        let (expected_child, expiry, payload): (String, i64, Vec<u8>) =
            rusqlite::Connection::open(a.runtime.join("authz.db"))
                .unwrap()
                .query_row(
                    "SELECT child_session_id, exp, payload FROM paired_start_sends
                     WHERE source_session=?1 AND idem=?2",
                    [S, key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
        if expire_envelope {
            std::fs::remove_file(&short_lifetime).unwrap();
            let signed: Value = serde_json::from_slice(&payload).unwrap();
            assert_eq!(signed["exp"], expiry);
            assert_eq!(signed["iat"].as_i64().unwrap() + 6, expiry);
            wait_until("the signed request actually expired", 10, || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64
                    > expiry
            })
            .await;
        }
        let retry = mcp.tool("sessions_handoff", request).await;
        if preflight_failure {
            let failure = retry.unwrap_err();
            assert!(failure.contains("refused the start (failed:"), "{failure}");
            assert_eq!(b.authz_count(&format!(
                "SELECT COUNT(*) FROM op_journal WHERE session_id='{expected_child}' AND state='failed'"
            )), 1);
            assert_eq!(b.authz_count(&format!(
                "SELECT COUNT(*) FROM paired_session_starts WHERE child_session_id='{expected_child}'"
            )), 0);
            assert!(!b
                .stubs
                .join(format!("claude.pid.{expected_child}"))
                .exists());
            continue;
        }
        let retry = retry.unwrap();
        assert_eq!(retry["session_id"], expected_child);
        assert_eq!(retry["status"], "started");
        wait_until(
            "the recovered child reached the agent executable",
            10,
            || {
                std::fs::read_to_string(b.stubs.join("claude.runs"))
                    .unwrap_or_default()
                    .contains(&expected_child)
            },
        )
        .await;
        let launches = std::fs::read_to_string(b.stubs.join("claude.runs")).unwrap();
        assert_eq!(
            launches
                .lines()
                .filter(|line| line.contains(&expected_child))
                .count(),
            1
        );
    }

    let count_children = || {
        std::fs::read_dir(&b.stubs)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("claude.pid.")
            })
            .count()
    };
    let launches_before = count_children();
    let same_key = json!({
        "brief": "start concurrently",
        "idempotency_key": "concurrent",
        "agent": "claude",
        "machine": machine_label,
    });
    let mut other = a.mcp(S, false, &[]).await;
    let (first, second) = tokio::join!(
        mcp.tool("sessions_handoff", same_key.clone()),
        other.tool("sessions_handoff", same_key)
    );
    let concurrent = first
        .or(second)
        .expect("one concurrent caller must confirm the launch");
    let concurrent_id = concurrent["session_id"].as_str().unwrap();
    let count_launches = |id: &str| {
        std::fs::read_to_string(b.stubs.join("claude.runs"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(id))
            .count()
    };
    wait_until("the concurrent request launched a child", 10, || {
        count_launches(concurrent_id) > 0
    })
    .await;
    assert_eq!(count_launches(concurrent_id), 1);
    assert_eq!(
        count_children(),
        launches_before + 1,
        "the concurrent requests must not launch an additional child",
    );

    // 3. No cwd → target's startup folder (B's default `work` folder).
    let default_dir = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "pick your own folder",
                "idempotency_key": "paired-2",
                "agent": "claude",
                "machine": machine_label,
            }),
        )
        .await
        .unwrap();
    let default_child = default_dir["session_id"].as_str().unwrap().to_owned();
    let default_cwd: String = rusqlite::Connection::open_with_flags(
        b.runtime.join("authz.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT cwd FROM sessions WHERE session_id=?1",
        [&default_child],
        |r| r.get(0),
    )
    .unwrap();
    let canonical = std::fs::canonicalize(&b.work)
        .unwrap()
        .display()
        .to_string();
    assert!(
        default_cwd == b.work.to_string_lossy() || default_cwd == canonical,
        "default cwd {default_cwd} did not match {canonical}"
    );

    let home = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "use the target home",
                "idempotency_key": "paired-home",
                "agent": "claude",
                "machine": machine_label,
                "cwd": "~/different-project",
            }),
        )
        .await
        .unwrap();
    let home_child = home["session_id"].as_str().unwrap();
    let home_cwd: String = rusqlite::Connection::open(b.runtime.join("authz.db"))
        .unwrap()
        .query_row(
            "SELECT cwd FROM sessions WHERE session_id=?1",
            [home_child],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(home_cwd).unwrap(),
        std::fs::canonicalize(&explicit).unwrap()
    );

    let oversize = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "\\".repeat(8192),
                "idempotency_key": "paired-oversize",
                "agent": "claude",
                "machine": machine_label,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        oversize.contains("too large after JSON encoding")
            && oversize.contains("shorten the brief"),
        "{oversize}"
    );

    // 4. Missing directory → the target's own filesystem error.
    let missing = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "wrong place",
                "idempotency_key": "paired-3",
                "agent": "claude",
                "machine": machine_label,
                "cwd": "/no/such/directory/really-not-here",
            }),
        )
        .await
        .unwrap_err();
    assert!(
        missing.contains("does not exist on this host"),
        "unexpected missing-dir error: {missing}"
    );

    // 5. Unknown machine name is rejected with the candidate list.
    let unknown = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "wrong machine",
                "idempotency_key": "paired-4",
                "agent": "claude",
                "machine": "no-such-label",
            }),
        )
        .await
        .unwrap_err();
    assert!(
        unknown.contains("no paired machine matches") && unknown.contains(&machine_label),
        "unknown-machine error: {unknown}"
    );

    // 6. Guest-writable source: block paired starts via paired_tools_allowed.
    let grant_guest = format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES('guestcred','agent','ed25519',x'deadbeef','guest','session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{S}','session.write',0,NULL);"
    );
    a.authz_sql(&grant_guest);
    let guest_blocked = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "blocked",
                "idempotency_key": "paired-5",
                "agent": "claude",
                "machine": machine_label,
                "cwd": &cwd_on_b,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        guest_blocked.contains("Other people can type into this session"),
        "guest-writable error: {guest_blocked}"
    );
    let guest_end = mcp
        .tool("sessions_end", json!({"session_id": child}))
        .await
        .unwrap_err();
    assert!(
        guest_end.contains("Other people can type into this session"),
        "{guest_end}"
    );
    // Clean the fake guest grant up: the rest of the test wants the normal rule.
    let remove_guest = "DELETE FROM grants WHERE cred_id='guestcred'; DELETE FROM credentials WHERE cred_id='guestcred';";
    a.authz_sql(remove_guest);

    let barrier = root.join("channel-write-barrier");
    std::fs::create_dir(&barrier).unwrap();
    let extra = [("CONVERSATIONS_TEST_PEER_BEFORE_WRITE", barrier.as_path())];
    let mut paused = a.mcp(S, false, &extra).await;
    // Exercise more aborts than the host's four peer slots.
    for (tool, args) in [
        (
            "sessions_handoff",
            json!({
                "brief": "prepared before a guest grant",
                "idempotency_key": "paired-write-guard",
                "agent": "claude",
                "machine": b_id,
            }),
        ),
        ("sessions_end", json!({"session_id": child})),
    ]
    .into_iter()
    .cycle()
    .take(6)
    {
        let hold = barrier.join("hold");
        let ready = barrier.join("ready");
        std::fs::write(&hold, b"hold").unwrap();
        let (result, ()) = tokio::join!(paused.tool(tool, args), async {
            wait_until("the paired request is ready to write", 8, || ready.exists()).await;
            a.authz_sql(&grant_guest);
            std::fs::remove_file(ready).unwrap();
            std::fs::remove_file(hold).unwrap();
        });
        let error = result.unwrap_err();
        assert!(
            error.contains("Other people can type into this session"),
            "{tool}: {error}"
        );
        a.authz_sql(remove_guest);
    }
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts WHERE idem='paired-write-guard'"),
        0
    );

    let hold = barrier.join("hold");
    let ready = barrier.join("ready");
    std::fs::write(&hold, b"hold").unwrap();
    let (collision, collided_child) = tokio::join!(
        paused.tool(
            "sessions_handoff",
            json!({
                "brief": "a colliding paired start",
                "idempotency_key": "paired-collision",
                "agent": "claude",
                "machine": b_id,
            }),
        ),
        async {
            wait_until("the colliding request is ready", 8, || ready.exists()).await;
            let child: String = rusqlite::Connection::open(a.runtime.join("authz.db"))
                .unwrap()
                .query_row(
                    "SELECT child_session_id FROM paired_start_sends
                     WHERE source_session=?1 AND idem='paired-collision'",
                    [S],
                    |row| row.get(0),
                )
                .unwrap();
            b.start_session(&child).await;
            std::fs::remove_file(ready).unwrap();
            std::fs::remove_file(hold).unwrap();
            child
        }
    );
    let collision = collision.unwrap_err();
    assert!(collision.contains("session already exists"), "{collision}");
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts WHERE idem='paired-collision'"),
        0,
    );
    let refused_end = mcp
        .tool("sessions_end", json!({ "session_id": collided_child }))
        .await
        .unwrap_err();
    assert!(
        refused_end.contains("paired target refused the end"),
        "{refused_end}"
    );

    a.start_session(U).await;
    let mut another_source = a.mcp(U, false, &[]).await;
    let wrong_source = another_source
        .tool("sessions_end", json!({"session_id": child}))
        .await
        .unwrap_err();
    assert!(
        wrong_source.contains("did not start the session"),
        "{wrong_source}"
    );
    assert!(!b.stubs.join(format!("claude.done.{child}")).exists());

    let pid_file = b.stubs.join(format!("claude.pid.{child}"));
    wait_until("the exact paired child started", 10, || pid_file.exists()).await;
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let child_alive = || {
        std::process::Command::new("/bin/ps")
            .args(["-p", pid.trim(), "-o", "pid="])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(child_alive(), "the child was not running before the end");

    let hold = admitted_barrier.join("hold");
    let ready = admitted_barrier.join("ready");
    std::fs::write(&hold, b"hold").unwrap();
    let (target_guest_end, ()) = tokio::join!(
        mcp.tool("sessions_end", json!({"session_id": child})),
        async {
            wait_until("target admitted the end", 8, || ready.exists()).await;
            b.authz_sql(&grant_guest.replace(S, &child));
            std::fs::remove_file(&ready).unwrap();
            std::fs::remove_file(&hold).unwrap();
        }
    );
    let target_guest_end = target_guest_end.unwrap_err();
    assert!(
        target_guest_end.contains("recipient session allows guest typing"),
        "{target_guest_end}"
    );
    assert!(
        child_alive(),
        "the target delivered an end after adding a guest writer"
    );
    b.authz_sql(remove_guest);

    // 7. sessions_end on a paired-started child routes to the target over the
    // private channel. The target records a journal entry for the signed
    // end; a session this source never started is refused.
    let ended = mcp
        .tool("sessions_end", json!({ "session_id": child }))
        .await
        .unwrap();
    assert_eq!(ended["status"], "ending", "{ended}");
    assert_eq!(ended["machine"], machine_label);
    wait_until("the exact paired child exited", 10, || !child_alive()).await;
    let end_record: String = rusqlite::Connection::open_with_flags(
        b.runtime.join("authz.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT result FROM op_journal WHERE cap='session.write' AND state='done' AND session_id=?1",
        [&child],
        |r| r.get(0),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&end_record).unwrap(),
        json!({"event": "paired_end", "source_host": a_id, "source_session": S, "child_session": child})
    );
    // A random UUID that this source never started is refused: it is not in
    // paired_start_sends, so the end goes to the local socket path and fails
    // because the local host has no such registered session.
    let stranger = uuid::Uuid::new_v4().hyphenated().to_string();
    let stranger_err = mcp
        .tool("sessions_end", json!({ "session_id": stranger }))
        .await
        .unwrap_err();
    assert!(
        !stranger_err.is_empty(),
        "ending an unknown session must fail"
    );

    let mut c = NativeHost::new(
        &root.join("c"),
        &central.url,
        json!({"candidate_ips": ["127.0.0.1"]}),
    );
    c.start().await;
    let c_id = c.id();
    let (c_key, _) = c.agent_key();
    b.cli(&[
        "credential",
        "add",
        "--kind",
        "owner",
        "--alg",
        "ed25519",
        "--public-key",
        &c_key,
        "--label",
        "independent third-machine grants",
        "--grant",
        "session.start",
        "--grant",
        "session.write",
    ]);
    *central.hostile.blocked_relay.lock().unwrap() = Some(b_id.clone());
    a.cli(&["machine", "pair", &c_id]);
    c.cli(&["machine", "pair", &a_id]);
    c.cli(&["machine", "pair", &b_id]);
    *central.hostile.blocked_relay.lock().unwrap() = None;
    assert_eq!(c.authz_count(&format!(
        "SELECT COUNT(*) FROM paired_machines WHERE unpaired_at IS NULL AND host_id IN ('{a_id}', '{b_id}')"
    )), 2);
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM paired_machines WHERE unpaired_at IS NULL AND host_id='{c_id}'"
        )),
        0
    );
    let other_target = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": brief,
                "idempotency_key": "paired-1",
                "agent": "claude",
                "machine": c_id,
                "cwd": &cwd_on_b,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        other_target.contains("already used") && other_target.contains("another machine"),
        "{other_target}"
    );
    assert!(!c.stubs.join("claude.runs").exists());

    c.start_session(T).await;
    let mut third_machine = c.mcp(T, false, &[]).await;
    let third_start = third_machine
        .tool(
            "sessions_handoff",
            json!({
                "brief": "the target did not pair this machine",
                "idempotency_key": "third-machine-denied",
                "machine": b_id,
                "agent": "claude",
            }),
        )
        .await
        .unwrap_err();
    assert!(
        third_start.contains("only a currently paired machine"),
        "{third_start}"
    );
    // Supply just the routing record a source would use, leaving the end
    // decision to B for a genuine child started by A.
    c.authz_sql(&format!(
        "UPDATE paired_start_sends SET child_session_id='{concurrent_id}'
         WHERE source_session='{T}' AND idem='third-machine-denied'"
    ));
    let third_end = third_machine
        .tool(
            "sessions_end",
            json!({
                "session_id": concurrent_id,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        third_end.contains("only a currently paired machine"),
        "{third_end}"
    );
    assert!(!b
        .stubs
        .join(format!("claude.done.{concurrent_id}"))
        .exists());

    // 8. Unpair on B: a paired start is refused from A, even if A's local
    // pairing is still there (because the notification from B never arrived).
    std::fs::write(&hold, b"hold").unwrap();
    let (admitted_start, unpair) = tokio::join!(
        mcp.tool(
            "sessions_handoff",
            json!({
                "brief": "pairing revoked during start",
                "idempotency_key": "start-admitted-before-unpair",
                "machine": b_id,
                "agent": "claude",
            })
        ),
        async {
            wait_until("target admitted the start", 8, || ready.exists()).await;
            *central.hostile.blocked_relay.lock().unwrap() = Some(a_id.clone());
            let unpair = b.cli(&["machine", "unpair", "--yes", &a_id]);
            *central.hostile.blocked_relay.lock().unwrap() = None;
            std::fs::remove_file(&ready).unwrap();
            std::fs::remove_file(&hold).unwrap();
            unpair
        },
    );
    let admitted_start = admitted_start.unwrap_err();
    assert!(
        admitted_start.contains("only a currently paired machine")
            || admitted_start.contains("no signed answer"),
        "{admitted_start}"
    );
    let admitted_child: String = rusqlite::Connection::open(a.runtime.join("authz.db"))
        .unwrap()
        .query_row(
            "SELECT child_session_id FROM paired_start_sends
             WHERE source_session=?1 AND idem='start-admitted-before-unpair'",
            [S],
            |row| row.get(0),
        )
        .unwrap();
    // Unpair can also close the active channel before it carries the refusal.
    // In either case the target must have refused the already admitted effect.
    wait_until("the target journal rejected the admitted start", 10, || {
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM op_journal WHERE session_id='{admitted_child}'
             AND state='failed' AND result='authority_revoked'"
        )) == 1
    })
    .await;
    assert!(!b
        .stubs
        .join(format!("claude.pid.{admitted_child}"))
        .exists());
    let (_, a_kid) = a.agent_key();
    assert_eq!(
        b.authz_count(&format!(
            "SELECT COUNT(*) FROM grants WHERE cred_id='{a_kid}' AND cap='session.start' AND revoked_at IS NULL"
        )),
        1,
        "an independent grant must still be active after unpairing",
    );
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts WHERE idem='start-admitted-before-unpair' AND state='started'"),
        0,
    );
    assert!(unpair.contains("could not be told"), "{unpair}");
    assert_eq!(
        a.authz_count(&format!(
            "SELECT COUNT(*) FROM paired_machines WHERE unpaired_at IS NULL AND host_id='{b_id}'"
        )),
        1
    );
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_machines WHERE unpaired_at IS NULL"),
        0
    );
    let offers_before = central.recorded.relay_requests(&b_id, "peer_offer");
    let after_unpair = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "too late",
                "idempotency_key": "paired-6",
                "agent": "claude",
                "machine": b_id,
                "cwd": &cwd_on_b,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        after_unpair.contains("only a currently paired machine"),
        "{after_unpair}"
    );
    assert!(central.recorded.relay_requests(&b_id, "peer_offer") > offers_before);
    let end_after_unpair = mcp
        .tool("sessions_end", json!({"session_id": concurrent_id}))
        .await
        .unwrap_err();
    assert!(
        end_after_unpair.contains("only a currently paired machine"),
        "{end_after_unpair}"
    );

    a.authz_sql("UPDATE paired_machines SET label='same label' WHERE unpaired_at IS NULL");
    let ambiguous = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "ambiguous destination",
                "idempotency_key": "paired-ambiguous",
                "agent": "claude",
                "machine": "same label",
            }),
        )
        .await
        .unwrap_err();
    assert!(
        ambiguous.contains("more than one paired machine")
            && ambiguous.matches("same label (").count() == 2,
        "{ambiguous}"
    );

    // A local handoff requires no paired target and starts its child on A.
    let before_b = b.authz_count("SELECT COUNT(*) FROM paired_session_starts");
    let local = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "local work",
                "idempotency_key": "local-after-paired",
                "agent": "claude",
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        b.authz_count("SELECT COUNT(*) FROM paired_session_starts"),
        before_b
    );
    assert!(local["session_id"].as_str().is_some(), "{local}");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_start_and_end_refuse_rewritten_relay_signaling() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let central = start_central(&root.join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&root.join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&root.join("b"), &central.url, transport.clone());
    let mut c = NativeHost::new(&root.join("c"), &central.url, transport);
    a.start().await;
    b.start().await;
    c.start().await;
    a.start_session(S).await;
    let (a_id, b_id, c_id) = (a.id(), b.id(), c.id());
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);
    let mut mcp = a.mcp(S, false, &[]).await;

    let challenge = std::sync::Arc::new(std::sync::Mutex::new(None));
    let capture = challenge.clone();
    *central.hostile.answer.lock().unwrap() = Some(Box::new(move |answer| {
        if answer["type"] == "peer_challenge" {
            *capture.lock().unwrap() = Some(answer.clone());
        }
    }));
    let initial = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "create a child for the relay checks",
                "idempotency_key": "relay-original",
                "agent": "claude",
                "machine": b_id,
            }),
        )
        .await
        .unwrap();
    let child = initial["session_id"].as_str().unwrap();
    let old_challenge = challenge.lock().unwrap().take().unwrap();
    *central.hostile.answer.lock().unwrap() = None;

    for case in ["altered", "replayed", "redirected"] {
        match case {
            "altered" => {
                *central.hostile.answer.lock().unwrap() = Some(Box::new(|answer| {
                    if answer["type"] == "peer_answer" {
                        let amended = answer["sdp"].as_str().unwrap().replacen(
                            "a=",
                            "a=x-test-mutation:1\r\na=",
                            1,
                        );
                        answer["sdp"] = json!(amended);
                    }
                }));
            }
            "replayed" => {
                let captured = old_challenge.clone();
                *central.hostile.answer.lock().unwrap() = Some(Box::new(move |answer| {
                    if answer["type"] == "peer_challenge" {
                        *answer = captured.clone();
                    }
                }));
            }
            "redirected" => {
                *central.hostile.reroute_peer.lock().unwrap() = Some((b_id.clone(), c_id.clone()));
            }
            _ => unreachable!(),
        }
        assert!(
            mcp.tool(
                "sessions_handoff",
                json!({
                    "brief": "relay-edited signaling must prevent launch",
                    "idempotency_key": format!("relay-{case}"),
                    "agent": "claude",
                    "machine": b_id,
                })
            )
            .await
            .is_err(),
            "{case} start was accepted"
        );
        assert!(
            mcp.tool("sessions_end", json!({"session_id": child}))
                .await
                .is_err(),
            "{case} end was accepted"
        );
        *central.hostile.answer.lock().unwrap() = None;
        *central.hostile.reroute_peer.lock().unwrap() = None;
        assert_eq!(
            b.authz_count("SELECT COUNT(*) FROM paired_session_starts"),
            1
        );
        assert_eq!(
            b.authz_count("SELECT COUNT(*) FROM op_journal WHERE cap='session.write'"),
            0
        );
        assert_eq!(
            c.authz_count("SELECT COUNT(*) FROM paired_session_starts"),
            0
        );
        assert!(!b.stubs.join(format!("claude.done.{child}")).exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_tools_expose_same_project_roster_and_history_with_strict_isolation() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, json!({}));
    host.start().await;
    host.start_session(S).await;
    host.start_session(T).await;
    host.start_session(U).await;

    let stopped = "11111111-2222-4333-8444-555555555555";
    let ungrouped = "66666666-7777-4888-8999-aaaaaaaaaaaa";
    host.start_session(ungrouped).await;
    host.authz_sql(&format!(
        "INSERT INTO sessions(session_id,agent,cwd,resume_id,launcher,adk_statusline,origin,created_at,updated_at)
         VALUES('{stopped}','claude','/tmp/alpha-stopped','{stopped}','opencode',0,'signed_start',100,100);"
    ));

    let p1 = "aaaaaaaa-1111-4111-8111-111111111111";
    let p2 = "bbbbbbbb-2222-4222-8222-222222222222";
    let projects_path = host.runtime.join("projects.db");
    {
        let conn = rusqlite::Connection::open(&projects_path).unwrap();
        std::fs::set_permissions(&projects_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,color TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
             CREATE TABLE project_sessions(session_id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE);
             CREATE INDEX project_members ON project_sessions(project_id,session_id);
             PRAGMA user_version = 2;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'Alpha','Alpha project work','emerald','2026-12-11T00:00:00Z','2026-12-11T00:00:00Z')",
            [p1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'Beta','Secret beta work','rose','2026-12-11T00:00:00Z','2026-12-11T00:00:00Z')",
            [p2],
        )
        .unwrap();
        for (sid, pid) in [(S, p1), (T, p1), (stopped, p1), (U, p2)] {
            conn.execute(
                "INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2)",
                [sid, pid],
            )
            .unwrap();
        }
    }

    // Seed transcripts for live sibling T, stopped sibling `stopped`, and other-project session U.
    let history_path = host.runtime.join("history.db");
    {
        let conn = rusqlite::Connection::open(&history_path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        std::fs::set_permissions(&history_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS imported_sessions(session_id TEXT PRIMARY KEY, title TEXT, remote_cwd TEXT);
             CREATE TABLE IF NOT EXISTS local_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS messages(session_id TEXT NOT NULL, uuid TEXT NOT NULL, seq INTEGER NOT NULL, message_json TEXT NOT NULL, sha256 BLOB NOT NULL, agent TEXT NOT NULL, native_id TEXT NOT NULL, source TEXT NOT NULL, first_ingested INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(session_id, uuid));
             CREATE TABLE IF NOT EXISTS linear_refs(session_id TEXT NOT NULL, url TEXT NOT NULL, workspace TEXT NOT NULL, kind TEXT NOT NULL, identifier TEXT NOT NULL, unlinked INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(session_id,url));
             CREATE TABLE IF NOT EXISTS linear_backfilled(session_id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS terminal_prs(session_id TEXT NOT NULL, url TEXT NOT NULL, PRIMARY KEY(session_id, url));
             CREATE TABLE IF NOT EXISTS host_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS messages_by_session ON messages(session_id, seq);
             CREATE INDEX IF NOT EXISTS messages_activity ON messages(session_id, updated_at);
             CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(text, session_id UNINDEXED, uuid UNINDEXED, tokenize = 'unicode61');
             PRAGMA user_version = 6;",
        )
        .unwrap();
        let insert_msg = |sid: &str,
                          uuid: &str,
                          seq: i64,
                          role: &str,
                          text: &str,
                          blocks: Value,
                          ts: i64| {
            let msg = json!({
                "uuid": uuid,
                "parent_uuid": null,
                "is_sidechain": false,
                "role": role,
                "kind": "mixed",
                "timestamp": "2026-12-11T10:00:00Z",
                "model": null,
                "text": text,
                "blocks": blocks,
                "usage": null,
                "raw": {},
            })
            .to_string();
            conn.execute(
                "INSERT INTO messages(session_id,uuid,seq,message_json,sha256,agent,native_id,source,first_ingested,updated_at)
                 VALUES(?1,?2,?3,?4,x'00','claude',?1,'fixture',?5,?5)",
                rusqlite::params![sid, uuid, seq, msg, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages_fts(text,session_id,uuid) VALUES(?1,?2,?3)",
                rusqlite::params![text, sid, uuid],
            )
            .unwrap();
        };
        insert_msg(
            T,
            "t-1",
            1001,
            "user",
            "Check deployment zebraalphaplan in sibling T",
            json!([{"type": "text", "text": "Check deployment zebraalphaplan in sibling T"}]),
            200,
        );
        insert_msg(
            T,
            "t-2",
            1002,
            "assistant",
            "Checked config",
            json!([
                {"type": "thinking", "thinking": "HIDDEN_THOUGHT_SIBLING"},
                {"type": "text", "text": "Checked config"},
                {"type": "tool_use", "id": "tu1", "name": "Read", "input": {"path": "deploy.yaml"}},
                {"type": "tool_result", "tool_use_id": "tu1", "content": "VERBOSE_TOOL_PAYLOAD"}
            ]),
            201,
        );
        insert_msg(
            stopped,
            "h-1",
            1,
            "user",
            "Historical zebraalphaplan notes from stopped session",
            json!([{"type": "text", "text": "Historical zebraalphaplan notes from stopped session"}]),
            150,
        );
        insert_msg(
            U,
            "u-1",
            1,
            "user",
            "CONFIDENTIAL_BETA_SECRET zebraalphaplan in project Beta",
            json!([{"type": "text", "text": "CONFIDENTIAL_BETA_SECRET zebraalphaplan in project Beta"}]),
            300,
        );
        conn.execute(
            "INSERT INTO local_titles(session_id,title,updated_at) VALUES(?1,'Stopped design review',150)",
            [stopped],
        )
        .unwrap();
    }

    let mut mcp_s = host.mcp(S, false, &[]).await;
    let mut mcp_ungrouped = host.mcp(ungrouped, false, &[]).await;

    // 1. sessions_list tags local project metadata and same_project accurately.
    let peers = mcp_s.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(peers["local_project"]["id"], p1);
    assert_eq!(peers["local_project"]["name"], "Alpha");
    assert_eq!(peers["local_project"]["color"], "emerald");
    let peer_list = peers["sessions"].as_array().unwrap();
    let peer_t = peer_list.iter().find(|r| r["session_id"] == T).unwrap();
    assert_eq!(peer_t["project_id"], p1);
    assert_eq!(peer_t["project_name"], "Alpha");
    assert_eq!(peer_t["same_project"], true);
    let peer_u = peer_list.iter().find(|r| r["session_id"] == U).unwrap();
    assert_eq!(peer_u["project_id"], p2);
    assert_eq!(peer_u["project_name"], "Beta");
    assert_eq!(peer_u["same_project"], false);
    let peer_ungrouped = peer_list
        .iter()
        .find(|r| r["session_id"] == ungrouped)
        .unwrap();
    assert!(peer_ungrouped.get("project_id").is_none());

    // 2. project_sessions returns Alpha roster (active + stopped), never Beta.
    let roster = mcp_s.tool("project_sessions", json!({})).await.unwrap();
    assert_eq!(roster["project"]["id"], p1);
    assert_eq!(roster["project"]["name"], "Alpha");
    let members = roster["sessions"].as_array().unwrap();
    let member_ids: Vec<&str> = members
        .iter()
        .map(|m| m["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(members.len(), 3);
    assert!(member_ids.contains(&S));
    assert!(member_ids.contains(&T));
    assert!(member_ids.contains(&stopped));
    assert!(!member_ids.contains(&U));
    // Active sessions come before stopped sessions.
    assert_eq!(members.last().unwrap()["session_id"], stopped);
    assert_eq!(members.last().unwrap()["running"], false);
    assert_eq!(members.last().unwrap()["title"], "Stopped design review");
    assert_eq!(members.last().unwrap()["can_message"], false);
    let live_t = members.iter().find(|m| m["session_id"] == T).unwrap();
    assert_eq!(live_t["running"], true);
    assert_eq!(live_t["can_message"], true);

    let running_only = mcp_s
        .tool("project_sessions", json!({"include_stopped": false}))
        .await
        .unwrap();
    assert_eq!(running_only["sessions"].as_array().unwrap().len(), 2);

    // 3. Ungrouped session gets project: null and is refused on read/search.
    let empty_roster = mcp_ungrouped
        .tool("project_sessions", json!({}))
        .await
        .unwrap();
    assert!(empty_roster["project"].is_null());
    assert_eq!(empty_roster["sessions"], json!([]));
    assert!(mcp_ungrouped
        .tool("project_session_read", json!({"session_id": T}))
        .await
        .is_err());
    assert!(mcp_ungrouped
        .tool("project_session_search", json!({"query": "zebraalphaplan"}))
        .await
        .is_err());

    // 4. project_session_read works for active sibling T and stopped sibling `stopped`,
    //    summarizes tool calls by default, exposes details on opt-in, and refuses project Beta (U).
    let read_t = mcp_s
        .tool("project_session_read", json!({"session_id": T}))
        .await
        .unwrap();
    assert_eq!(read_t["untrusted_peer_content"], true);
    assert!(read_t["total_messages"].as_u64().unwrap() >= 2);
    let msgs_t = read_t["messages"].as_array().unwrap();
    let msg_t2 = msgs_t
        .iter()
        .find(|m| m["seq"] == 1002)
        .expect("seeded assistant turn in sibling T");
    assert!(msg_t2["text"].as_str().unwrap().contains("[tool: Read]"));
    assert!(!msg_t2["text"]
        .as_str()
        .unwrap()
        .contains("VERBOSE_TOOL_PAYLOAD"));
    assert!(!msg_t2["text"]
        .as_str()
        .unwrap()
        .contains("HIDDEN_THOUGHT_SIBLING"));

    let read_t_detailed = mcp_s
        .tool(
            "project_session_read",
            json!({"session_id": T, "after_seq": 1001, "include_tool_details": true}),
        )
        .await
        .unwrap();
    let detailed_msgs = read_t_detailed["messages"].as_array().unwrap();
    let detailed_t2 = detailed_msgs
        .iter()
        .find(|m| m["seq"] == 1002)
        .expect("detailed assistant turn after_seq=1001");
    assert!(detailed_t2["text"]
        .as_str()
        .unwrap()
        .contains("VERBOSE_TOOL_PAYLOAD"));
    assert!(!detailed_t2["text"]
        .as_str()
        .unwrap()
        .contains("HIDDEN_THOUGHT_SIBLING"));

    let read_stopped = mcp_s
        .tool("project_session_read", json!({"session_id": stopped}))
        .await
        .unwrap();
    assert_eq!(read_stopped["running"], false);
    assert!(read_stopped["messages"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Historical zebraalphaplan notes"));

    let cross_project = mcp_s
        .tool("project_session_read", json!({"session_id": U}))
        .await
        .unwrap_err();
    assert!(
        cross_project.contains("not in this session's project"),
        "{cross_project}"
    );
    let unknown = mcp_s
        .tool(
            "project_session_read",
            json!({"session_id": "99999999-9999-4999-8999-999999999999"}),
        )
        .await
        .unwrap_err();
    assert_eq!(cross_project, unknown);

    // 5. project_session_search finds matches in active T and stopped `stopped`, never Beta U.
    let search = mcp_s
        .tool("project_session_search", json!({"query": "zebraalphaplan"}))
        .await
        .unwrap();
    assert_eq!(search["untrusted_peer_content"], true);
    let hits = search["hits"].as_array().unwrap();
    let hit_sessions: std::collections::BTreeSet<&str> = hits
        .iter()
        .map(|h| h["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        hit_sessions,
        std::collections::BTreeSet::from([T, stopped]),
        "{hits:?}"
    );
    assert!(!serde_json::to_string(&search)
        .unwrap()
        .contains("CONFIDENTIAL_BETA_SECRET"));
    let cross_search = mcp_s
        .tool(
            "project_session_search",
            json!({"query": "zebraalphaplan", "session_id": U}),
        )
        .await
        .unwrap_err();
    assert!(
        cross_search.contains("not in this session's project"),
        "{cross_search}"
    );

    // Valid same-project session_id filter narrows results to that single session.
    let filtered_search = mcp_s
        .tool(
            "project_session_search",
            json!({"query": "zebraalphaplan", "session_id": stopped}),
        )
        .await
        .unwrap();
    let filtered_hits = filtered_search["hits"].as_array().unwrap();
    assert_eq!(filtered_hits.len(), 1);
    assert_eq!(filtered_hits[0]["session_id"], stopped);
    assert_eq!(filtered_hits[0]["running"], false);

    // 6. Guest-writable session is refused on all project tools and stripped of project metadata.
    host.authz_sql(&format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES('guestcred','agent','ed25519',x'deadbeef','guest','session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{S}','session.write',0,NULL);
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{T}','session.write',0,NULL);"
    ));
    let shared_peers = mcp_s.tool("sessions_list", json!({})).await.unwrap();
    assert!(shared_peers.get("local_project").is_none());
    assert!(shared_peers["sessions"][0].get("project_id").is_none());
    for (tool, args) in [
        ("project_sessions", json!({})),
        ("project_session_read", json!({"session_id": T})),
        ("project_session_search", json!({"query": "zebraalphaplan"})),
    ] {
        let err = mcp_s.tool(tool, args).await.unwrap_err();
        assert!(err.contains("Other people can type"), "{tool}: {err}");
    }

    // 7. Nothing about private projects or sibling transcripts reached central.
    for marker in [p1, p2, "zebraalphaplan", "CONFIDENTIAL_BETA_SECRET"] {
        assert!(
            central.recorded.containing(marker).is_empty(),
            "private project marker leaked to central: {marker}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_handoff_project_inheritance_is_opt_in_and_strictly_validated() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let mut host = NativeHost::new(&temp.path().join("a"), &central.url, json!({}));
    host.start().await;
    host.start_session(S).await;

    let p1 = "cccccccc-1111-4111-8111-111111111111";
    let p2 = "dddddddd-2222-4222-8222-222222222222";
    let projects_path = host.runtime.join("projects.db");
    {
        let conn = rusqlite::Connection::open(&projects_path).unwrap();
        std::fs::set_permissions(&projects_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,color TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
             CREATE TABLE project_sessions(session_id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE);
             CREATE INDEX project_members ON project_sessions(project_id,session_id);
             PRAGMA user_version = 2;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'SourceProject',NULL,'blue','2026-12-11T00:00:00Z','2026-12-11T00:00:00Z')",
            [p1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'ExplicitProject',NULL,'amber','2026-12-11T00:00:00Z','2026-12-11T00:00:00Z')",
            [p2],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2)",
            [S, p1],
        )
        .unwrap();
    }

    let mut mcp = host.mcp(S, false, &[]).await;

    // 0. Solo owner-only session in a local project still surfaces `local_project` in sessions_list.
    let solo_peers = mcp.tool("sessions_list", json!({})).await.unwrap();
    assert_eq!(solo_peers["local_project"]["id"], p1);
    assert_eq!(solo_peers["local_project"]["name"], "SourceProject");
    assert_eq!(solo_peers["sessions"], json!([]));
    assert_eq!(solo_peers["central_status"], "source_not_listed");
    assert!(solo_peers["private_peer_hint"]
        .as_str()
        .unwrap()
        .contains("credential pair-peer"));

    // 1. Default handoff (inherit_project omitted) starts ungrouped.
    let ungrouped_child = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Default ungrouped task",
                "idempotency_key": "handoff-default-ungrouped",
                "agent": "claude",
            }),
        )
        .await
        .unwrap();
    assert!(ungrouped_child["project_id"].is_null());
    let ungrouped_id = ungrouped_child["session_id"].as_str().unwrap();

    // 2. Opt-in inherit_project=true assigns child to S's project (p1).
    let inherited = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Inherited project task",
                "idempotency_key": "handoff-inherit-p1",
                "agent": "claude",
                "inherit_project": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(inherited["project_id"], p1);
    let inherited_id = inherited["session_id"].as_str().unwrap();

    // Idempotent retry returns the same child and project_id; changing project args under same key fails.
    let retry = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Inherited project task",
                "idempotency_key": "handoff-inherit-p1",
                "agent": "claude",
                "inherit_project": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(retry["session_id"], inherited_id);
    assert_eq!(retry["project_id"], p1);
    let conflict = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Inherited project task",
                "idempotency_key": "handoff-inherit-p1",
                "agent": "claude",
                "project_id": p2,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        conflict.contains("idempotency key already used"),
        "{conflict}"
    );

    // 3. Explicit project_id assigns child to p2.
    let explicit = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Explicit project task",
                "idempotency_key": "handoff-explicit-p2",
                "agent": "claude",
                "project_id": p2,
            }),
        )
        .await
        .unwrap();
    assert_eq!(explicit["project_id"], p2);
    let explicit_id = explicit["session_id"].as_str().unwrap();

    // Confirm assignments in projects.db and via project_sessions.
    {
        let conn = rusqlite::Connection::open(&projects_path).unwrap();
        let lookup = |sid: &str| -> Option<String> {
            rusqlite::OptionalExtension::optional(conn.query_row(
                "SELECT project_id FROM project_sessions WHERE session_id=?1",
                [sid],
                |r| r.get(0),
            ))
            .unwrap()
        };
        assert_eq!(lookup(ungrouped_id), None);
        assert_eq!(lookup(inherited_id).as_deref(), Some(p1));
        assert_eq!(lookup(explicit_id).as_deref(), Some(p2));
    }

    // 3b. Idempotent retries remain stable even if source moves projects or an explicit target project is deleted.
    {
        let conn = rusqlite::Connection::open(&projects_path).unwrap();
        conn.execute(
            "UPDATE project_sessions SET project_id=?2 WHERE session_id=?1",
            [S, p2],
        )
        .unwrap();
    }
    let retry_after_move = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Inherited project task",
                "idempotency_key": "handoff-inherit-p1",
                "agent": "claude",
                "inherit_project": true,
            }),
        )
        .await
        .unwrap();
    assert_eq!(retry_after_move["session_id"], inherited_id);
    assert_eq!(retry_after_move["project_id"], p1);

    {
        let conn = rusqlite::Connection::open(&projects_path).unwrap();
        conn.execute("DELETE FROM projects WHERE id=?1", [p2])
            .unwrap();
    }
    let retry_after_delete = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Explicit project task",
                "idempotency_key": "handoff-explicit-p2",
                "agent": "claude",
                "project_id": p2,
            }),
        )
        .await
        .unwrap();
    assert_eq!(retry_after_delete["session_id"], explicit_id);
    assert!(retry_after_delete["project_id"].is_null());

    // Source is now ungrouped (p2 deleted): inherit_project=true starts ungrouped,
    // and cannot alias inherit_project=false under the same idempotency key.
    let ungrouped_inherit = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Ungrouped inherit",
                "idempotency_key": "handoff-ungrouped-inherit",
                "agent": "claude",
                "inherit_project": true,
            }),
        )
        .await
        .unwrap();
    assert!(ungrouped_inherit["project_id"].is_null());
    let mismatch_inherit = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Ungrouped inherit",
                "idempotency_key": "handoff-ungrouped-inherit",
                "agent": "claude",
                "inherit_project": false,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        mismatch_inherit.contains("idempotency key already used"),
        "{mismatch_inherit}"
    );

    // 4. Validation errors: both flags, unknown project_id, paired machine + project.
    let both_err = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Bad both",
                "idempotency_key": "handoff-both",
                "agent": "claude",
                "inherit_project": true,
                "project_id": p2,
            }),
        )
        .await
        .unwrap_err();
    assert!(both_err.contains("not both"), "{both_err}");

    let unknown_err = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Unknown project",
                "idempotency_key": "handoff-unknown-proj",
                "agent": "claude",
                "project_id": "eeeeeeee-3333-4333-8333-333333333333",
            }),
        )
        .await
        .unwrap_err();
    assert!(
        unknown_err.contains("unknown local project"),
        "{unknown_err}"
    );

    let paired_err = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Paired with project",
                "idempotency_key": "handoff-paired-proj",
                "agent": "claude",
                "machine": "other-mac",
                "inherit_project": true,
            }),
        )
        .await
        .unwrap_err();
    assert!(paired_err.contains("host-scoped"), "{paired_err}");

    // 5. Guest-writable source cannot assign handoff children to local projects.
    host.authz_sql(&format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES('guestcred','agent','ed25519',x'deadbeef','guest','session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{S}','session.write',0,NULL);"
    ));
    let guest_err = mcp
        .tool(
            "sessions_handoff",
            json!({
                "brief": "Guest trying to assign project",
                "idempotency_key": "handoff-guest-proj",
                "agent": "claude",
                "inherit_project": true,
            }),
        )
        .await
        .unwrap_err();
    assert!(guest_err.contains("Other people can type"), "{guest_err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_machine_mcp_project_discovery_read_and_search() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    let mut a = NativeHost::new(&temp.path().join("a"), &central.url, transport.clone());
    let mut b = NativeHost::new(&temp.path().join("b"), &central.url, transport);
    a.start().await;
    b.start().await;
    a.start_session(S).await;
    b.start_session(T).await;
    b.start_session(U).await;

    let remote_stopped = "33333333-4444-4555-8666-777777777777";
    b.authz_sql(&format!(
        "INSERT INTO sessions(session_id,agent,cwd,resume_id,launcher,adk_statusline,origin,created_at,updated_at)
         VALUES('{remote_stopped}','claude','/tmp/remote-alpha-stopped','{remote_stopped}','opencode',0,'signed_start',100,100);"
    ));

    let a_id = a.id();
    let b_id = b.id();
    a.cli(&["machine", "pair", &b_id]);
    b.cli(&["machine", "pair", &a_id]);

    let p1 = "cccccccc-1111-4111-8111-111111111111";
    let p2 = "dddddddd-2222-4222-8222-222222222222";

    let init_projects = |dir: &std::path::Path, memberships: &[(&str, &str)]| {
        let path = dir.join("projects.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,color TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
             CREATE TABLE project_sessions(session_id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE);
             CREATE INDEX project_members ON project_sessions(project_id,session_id);
             PRAGMA user_version = 2;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'Shared Alpha','Cross-device project','emerald','2026-12-12T00:00:00Z','2026-12-12T00:00:00Z')",
            [p1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'Private Beta','Other project','rose','2026-12-12T00:00:00Z','2026-12-12T00:00:00Z')",
            [p2],
        )
        .unwrap();
        for (sid, pid) in memberships {
            conn.execute(
                "INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2)",
                [sid, pid],
            )
            .unwrap();
        }
    };
    init_projects(&a.runtime, &[(S, p1)]);
    init_projects(&b.runtime, &[(T, p1), (remote_stopped, p1), (U, p2)]);

    let seed_history = |dir: &std::path::Path,
                        rows: &[(&str, &str, i64, &str, &str, Value, i64)],
                        titles: &[(&str, &str)]| {
        let path = dir.join("history.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS imported_sessions(session_id TEXT PRIMARY KEY, title TEXT, remote_cwd TEXT);
             CREATE TABLE IF NOT EXISTS local_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS messages(session_id TEXT NOT NULL, uuid TEXT NOT NULL, seq INTEGER NOT NULL, message_json TEXT NOT NULL, sha256 BLOB NOT NULL, agent TEXT NOT NULL, native_id TEXT NOT NULL, source TEXT NOT NULL, first_ingested INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(session_id, uuid));
             CREATE TABLE IF NOT EXISTS linear_refs(session_id TEXT NOT NULL, url TEXT NOT NULL, workspace TEXT NOT NULL, kind TEXT NOT NULL, identifier TEXT NOT NULL, unlinked INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(session_id,url));
             CREATE TABLE IF NOT EXISTS linear_backfilled(session_id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS terminal_prs(session_id TEXT NOT NULL, url TEXT NOT NULL, PRIMARY KEY(session_id, url));
             CREATE TABLE IF NOT EXISTS host_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS messages_by_session ON messages(session_id, seq);
             CREATE INDEX IF NOT EXISTS messages_activity ON messages(session_id, updated_at);
             CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(text, session_id UNINDEXED, uuid UNINDEXED, tokenize = 'unicode61');
             PRAGMA user_version = 6;",
        )
        .unwrap();
        for (sid, uuid, seq, role, text, blocks, ts) in rows {
            let msg = json!({
                "uuid": uuid,
                "parent_uuid": null,
                "is_sidechain": false,
                "role": role,
                "kind": "mixed",
                "timestamp": "2026-12-12T10:00:00Z",
                "model": null,
                "text": text,
                "blocks": blocks,
                "usage": null,
                "raw": {},
            })
            .to_string();
            conn.execute(
                "INSERT INTO messages(session_id,uuid,seq,message_json,sha256,agent,native_id,source,first_ingested,updated_at)
                 VALUES(?1,?2,?3,?4,x'00','claude',?1,'fixture',?5,?5)",
                rusqlite::params![sid, uuid, seq, msg, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages_fts(text, session_id, uuid) VALUES(?1, ?2, ?3)",
                rusqlite::params![text, sid, uuid],
            )
            .unwrap();
        }
        for (sid, title) in titles {
            conn.execute(
                "INSERT INTO host_titles(session_id, title, updated_at) VALUES(?1, ?2, 3000)
                 ON CONFLICT(session_id) DO UPDATE SET title = excluded.title",
                rusqlite::params![sid, title],
            )
            .unwrap();
        }
    };

    seed_history(
        &a.runtime,
        &[(
            S,
            "a-s-1",
            1001,
            "user",
            "Local laptop cobaltpairedplan notes",
            json!([{"type": "text", "text": "Local laptop cobaltpairedplan notes"}]),
            2000,
        )],
        &[(S, "Laptop coordinator")],
    );
    seed_history(
        &b.runtime,
        &[
            (
                T,
                "b-t-1",
                1001,
                "user",
                "Coder remote cobaltpairedplan kickoff",
                json!([{"type": "text", "text": "Coder remote cobaltpairedplan kickoff"}]),
                2001,
            ),
            (
                T,
                "b-t-2",
                1002,
                "assistant",
                "Remote reply secrettoolinput secrettooloutput",
                json!([
                    {"type": "thinking", "thinking": "hidden remote reasoning"},
                    {"type": "text", "text": "Checked remote module."},
                    {"type": "tool_use", "id": "tu-remote", "name": "Read", "input": {"path": "secrettoolinput.rs"}},
                    {"type": "tool_result", "tool_use_id": "tu-remote", "content": "secrettooloutput", "is_error": false}
                ]),
                2002,
            ),
            (
                remote_stopped,
                "b-rs-1",
                1001,
                "assistant",
                "Archived coder cobaltpairedplan summary",
                json!([{"type": "text", "text": "Archived coder cobaltpairedplan summary"}]),
                1500,
            ),
            (
                U,
                "b-u-1",
                1001,
                "user",
                "Private beta secretbetatoken",
                json!([{"type": "text", "text": "Private beta secretbetatoken"}]),
                2005,
            ),
        ],
        &[
            (T, "Coder active worker"),
            (remote_stopped, "Remote archived plan"),
        ],
    );

    let mut mcp_a = a.mcp(S, false, &[]).await;

    // 1. project_sessions combines local S with paired Host B's Alpha sessions (active + stopped), never Beta U.
    let roster = mcp_a.tool("project_sessions", json!({})).await.unwrap();
    assert_eq!(roster["project"]["id"], p1);
    assert_eq!(roster["reachable_machines"].as_array().unwrap().len(), 1);
    assert_eq!(roster["unreachable_machines"], json!([]));
    let b_machine = roster["reachable_machines"][0].clone();
    let sessions = roster["sessions"].as_array().unwrap();
    let ids: Vec<&str> = sessions
        .iter()
        .map(|row| row["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 3, "{roster}");
    assert!(ids.contains(&S));
    assert!(ids.contains(&T));
    assert!(ids.contains(&remote_stopped));
    assert!(!ids.contains(&U));
    let row_s = sessions.iter().find(|r| r["session_id"] == S).unwrap();
    assert_eq!(row_s["local"], true);
    let row_t = sessions.iter().find(|r| r["session_id"] == T).unwrap();
    assert_eq!(row_t["local"], false);
    assert_eq!(row_t["running"], true);
    assert_eq!(row_t["title"], "Coder active worker");
    assert_eq!(row_t["machine"], b_machine);
    let row_rs = sessions
        .iter()
        .find(|r| r["session_id"] == remote_stopped)
        .unwrap();
    assert_eq!(row_rs["local"], false);
    assert_eq!(row_rs["running"], false);
    assert_eq!(row_rs["title"], "Remote archived plan");
    assert_eq!(row_rs["machine"], b_machine);

    let running_only = mcp_a
        .tool("project_sessions", json!({"include_stopped": false}))
        .await
        .unwrap();
    let running_ids: Vec<&str> = running_only["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(running_ids.len(), 2, "{running_only}");
    assert!(running_ids.contains(&S));
    assert!(running_ids.contains(&T));

    // 2. project_session_read reads active T and stopped remote_stopped on Host B,
    //    summarizes tools by default, exposes details on opt-in, supports after_seq, and refuses Beta U.
    let read_t = mcp_a
        .tool("project_session_read", json!({"session_id": T}))
        .await
        .unwrap();
    assert_eq!(read_t["untrusted_peer_content"], true);
    assert_eq!(read_t["local"], false);
    assert_eq!(read_t["machine"], b_machine);
    assert_eq!(read_t["title"], "Coder active worker");
    assert!(read_t["total_messages"].as_u64().unwrap() >= 2);
    let msg_t2 = read_t["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"] == 1002)
        .expect("remote message seq 1002");
    let text_t2 = msg_t2["text"].as_str().unwrap();
    assert!(text_t2.contains("Checked remote module."), "{text_t2}");
    assert!(text_t2.contains("[tool: Read]"), "{text_t2}");
    assert!(!text_t2.contains("hidden remote reasoning"), "{text_t2}");
    assert!(!text_t2.contains("secrettoolinput"), "{text_t2}");
    assert!(!text_t2.contains("secrettooloutput"), "{text_t2}");

    let read_t_details = mcp_a
        .tool(
            "project_session_read",
            json!({"session_id": T, "after_seq": 1001, "limit": 1, "include_tool_details": true}),
        )
        .await
        .unwrap();
    assert_eq!(read_t_details["has_earlier"], true);
    let detail_msg = &read_t_details["messages"].as_array().unwrap()[0];
    assert_eq!(detail_msg["seq"], 1002);
    let detail_text = detail_msg["text"].as_str().unwrap();
    assert!(detail_text.contains("secrettoolinput"), "{detail_text}");
    assert!(detail_text.contains("secrettooloutput"), "{detail_text}");
    assert!(
        !detail_text.contains("hidden remote reasoning"),
        "{detail_text}"
    );

    let read_stopped = mcp_a
        .tool(
            "project_session_read",
            json!({"session_id": remote_stopped}),
        )
        .await
        .unwrap();
    assert_eq!(read_stopped["running"], false);
    assert_eq!(read_stopped["local"], false);
    assert!(read_stopped["messages"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Archived coder cobaltpairedplan summary"));

    let read_beta_err = mcp_a
        .tool("project_session_read", json!({"session_id": U}))
        .await
        .unwrap_err();
    assert!(
        read_beta_err.contains("not in this session's project"),
        "{read_beta_err}"
    );

    // 3. project_session_search searches across Host A + Host B Alpha sessions, never Beta U.
    let search = mcp_a
        .tool(
            "project_session_search",
            json!({"query": "cobaltpairedplan"}),
        )
        .await
        .unwrap();
    assert_eq!(search["reachable_machines"], json!([b_machine]));
    assert_eq!(search["unreachable_machines"], json!([]));
    let hit_sids: Vec<&str> = search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["session_id"].as_str().unwrap())
        .collect();
    assert!(hit_sids.contains(&S), "{search}");
    assert!(hit_sids.contains(&T), "{search}");
    assert!(hit_sids.contains(&remote_stopped), "{search}");
    assert!(!hit_sids.contains(&U), "{search}");

    let narrowed = mcp_a
        .tool(
            "project_session_search",
            json!({"query": "cobaltpairedplan", "session_id": T}),
        )
        .await
        .unwrap();
    let narrowed_hits = narrowed["hits"].as_array().unwrap();
    assert_eq!(narrowed_hits.len(), 1, "{narrowed}");
    assert_eq!(narrowed_hits[0]["session_id"], T);
    assert_eq!(narrowed_hits[0]["local"], false);
    assert_eq!(narrowed_hits[0]["machine"], b_machine);

    assert!(mcp_a
        .tool(
            "project_session_search",
            json!({"query": "secretbetatoken", "session_id": U}),
        )
        .await
        .is_err());
    let beta_search = mcp_a
        .tool(
            "project_session_search",
            json!({"query": "secretbetatoken"}),
        )
        .await
        .unwrap();
    assert_eq!(beta_search["hits"], json!([]));

    // Over-long search queries fail validation up front instead of blaming paired machines.
    let too_long = "word ".repeat(60);
    let long_err = mcp_a
        .tool("project_session_search", json!({"query": too_long}))
        .await
        .unwrap_err();
    assert!(long_err.contains("maximum length"), "{long_err}");

    // Chunked remote history read works when limit > MAX_HISTORY_PAGE (32).
    {
        let conn = rusqlite::Connection::open(b.runtime.join("history.db")).unwrap();
        for i in 1..=36i64 {
            let seq = 2000 + i;
            let uuid = format!("b-chunk-{i}");
            let text = format!("chunk message {i}");
            let msg = json!({
                "uuid": uuid,
                "parent_uuid": null,
                "is_sidechain": false,
                "role": "assistant",
                "kind": "text",
                "timestamp": "2026-12-12T10:05:00Z",
                "model": null,
                "text": text,
                "blocks": [{"type": "text", "text": text}],
                "usage": null,
                "raw": {},
            })
            .to_string();
            conn.execute(
                "INSERT INTO messages(session_id,uuid,seq,message_json,sha256,agent,native_id,source,first_ingested,updated_at)
                 VALUES(?1,?2,?3,?4,x'00','claude',?1,'fixture',2100,2100)",
                rusqlite::params![remote_stopped, uuid, seq, msg],
            )
            .unwrap();
        }
    }
    let chunked = mcp_a
        .tool(
            "project_session_read",
            json!({"session_id": remote_stopped, "after_seq": 2000, "limit": 40}),
        )
        .await
        .unwrap();
    let chunk_msgs = chunked["messages"].as_array().unwrap();
    assert_eq!(chunk_msgs.len(), 36, "{chunked}");
    assert_eq!(chunk_msgs.first().unwrap()["seq"], 2001);
    assert_eq!(chunk_msgs.last().unwrap()["seq"], 2036);
    assert_eq!(chunked["has_earlier"], true);
    assert_eq!(chunked["has_more"], false);

    // 4. Guest-writable caller on Host A is still refused across all three tools.
    a.authz_sql(&format!(
        "INSERT INTO credentials(cred_id,kind,alg,public_key,label,ceiling,approved_at,auth) VALUES('guestcred','agent','ed25519',x'deadbeef','guest','session.write',0,'raw_key');
         INSERT INTO grants(cred_id,session_id,cap,granted_at,approver) VALUES('guestcred','{S}','session.write',0,NULL);"
    ));
    for (tool, args) in [
        ("project_sessions", json!({})),
        ("project_session_read", json!({"session_id": T})),
        (
            "project_session_search",
            json!({"query": "cobaltpairedplan"}),
        ),
    ] {
        let err = mcp_a.tool(tool, args).await.unwrap_err();
        assert!(err.contains("Other people can type"), "{tool}: {err}");
    }
    a.authz_sql("DELETE FROM grants WHERE cred_id='guestcred'; DELETE FROM credentials WHERE cred_id='guestcred';");

    // 5. Offline paired machine degrades gracefully for list/search and reports unreachable.
    drop(b);
    let offline_roster = mcp_a.tool("project_sessions", json!({})).await.unwrap();
    assert_eq!(offline_roster["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(offline_roster["sessions"][0]["session_id"], S);
    assert_eq!(
        offline_roster["unreachable_machines"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let offline_search = mcp_a
        .tool(
            "project_session_search",
            json!({"query": "cobaltpairedplan"}),
        )
        .await
        .unwrap();
    assert_eq!(offline_search["hits"].as_array().unwrap().len(), 1);
    assert_eq!(offline_search["hits"][0]["session_id"], S);
    assert_eq!(
        offline_search["unreachable_machines"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let offline_read_err = mcp_a
        .tool("project_session_read", json!({"session_id": T}))
        .await
        .unwrap_err();
    assert!(
        offline_read_err.contains("unreachable paired machines"),
        "{offline_read_err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn colleague_project_peer_mcp_discovery_read_search_and_revocation() {
    use base64::Engine;
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let central = start_central(&temp.path().join("central")).await;
    let transport = json!({"candidate_ips": ["127.0.0.1"]});
    // Bob runs Host A, Alice runs Host B — they are NOT paired machines.
    let mut bob = NativeHost::new(&temp.path().join("bob"), &central.url, transport.clone());
    let mut alice = NativeHost::new(&temp.path().join("alice"), &central.url, transport);
    bob.start().await;
    alice.start().await;
    bob.start_session(S).await;
    alice.start_session(T).await;
    alice.start_session(U).await;

    let p1 = "eeeeeeee-1111-4111-8111-111111111111";
    let p2 = "ffffffff-2222-4222-8222-222222222222";

    let init_projects = |dir: &std::path::Path, memberships: &[(&str, &str)]| {
        let path = dir.join("projects.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,color TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
             CREATE TABLE project_sessions(session_id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE);
             CREATE INDEX project_members ON project_sessions(project_id,session_id);
             PRAGMA user_version = 2;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'Shared Team','Team project','emerald','2026-12-12T00:00:00Z','2026-12-12T00:00:00Z')",
            [p1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,'Alice Secret','Private project','rose','2026-12-12T00:00:00Z','2026-12-12T00:00:00Z')",
            [p2],
        )
        .unwrap();
        for (sid, pid) in memberships {
            conn.execute(
                "INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2)",
                [sid, pid],
            )
            .unwrap();
        }
    };
    init_projects(&bob.runtime, &[(S, p1)]);
    init_projects(&alice.runtime, &[(T, p1), (U, p2)]);
    // Sync session_projects mirror on Alice's host (mirrors what Projects::assign does).
    alice.authz_sql(&format!(
        "INSERT OR REPLACE INTO session_projects(session_id, project_id, membership_epoch) VALUES('{T}','{p1}',1),('{U}','{p2}',1);"
    ));

    // Seed history on both hosts.
    let seed_history = |dir: &std::path::Path,
                        rows: &[(&str, &str, i64, &str, &str, i64)],
                        titles: &[(&str, &str)]| {
        let path = dir.join("history.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS imported_sessions(session_id TEXT PRIMARY KEY, title TEXT, remote_cwd TEXT);
             CREATE TABLE IF NOT EXISTS local_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS messages(session_id TEXT NOT NULL, uuid TEXT NOT NULL, seq INTEGER NOT NULL, message_json TEXT NOT NULL, sha256 BLOB NOT NULL, agent TEXT NOT NULL, native_id TEXT NOT NULL, source TEXT NOT NULL, first_ingested INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(session_id, uuid));
             CREATE TABLE IF NOT EXISTS linear_refs(session_id TEXT NOT NULL, url TEXT NOT NULL, workspace TEXT NOT NULL, kind TEXT NOT NULL, identifier TEXT NOT NULL, unlinked INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(session_id,url));
             CREATE TABLE IF NOT EXISTS linear_backfilled(session_id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS terminal_prs(session_id TEXT NOT NULL, url TEXT NOT NULL, PRIMARY KEY(session_id, url));
             CREATE TABLE IF NOT EXISTS host_titles(session_id TEXT PRIMARY KEY, title TEXT NOT NULL, updated_at INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS messages_by_session ON messages(session_id, seq);
             CREATE INDEX IF NOT EXISTS messages_activity ON messages(session_id, updated_at);
             CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(text, session_id UNINDEXED, uuid UNINDEXED, tokenize = 'unicode61');
             PRAGMA user_version = 6;",
        )
        .unwrap();
        for (sid, uuid, seq, role, text, ts) in rows {
            let msg = json!({
                "uuid": uuid,
                "parent_uuid": null,
                "is_sidechain": false,
                "role": role,
                "kind": "text",
                "timestamp": "2026-12-12T11:00:00Z",
                "model": null,
                "text": text,
                "blocks": [{"type": "text", "text": text}],
                "usage": null,
                "raw": {},
            })
            .to_string();
            conn.execute(
                "INSERT INTO messages(session_id,uuid,seq,message_json,sha256,agent,native_id,source,first_ingested,updated_at)
                 VALUES(?1,?2,?3,?4,x'00','claude',?1,'fixture',?5,?5)",
                rusqlite::params![sid, uuid, seq, msg, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages_fts(text, session_id, uuid) VALUES(?1, ?2, ?3)",
                rusqlite::params![text, sid, uuid],
            )
            .unwrap();
        }
        for (sid, title) in titles {
            conn.execute(
                "INSERT INTO host_titles(session_id, title, updated_at) VALUES(?1, ?2, 3000)
                 ON CONFLICT(session_id) DO UPDATE SET title = excluded.title",
                rusqlite::params![sid, title],
            )
            .unwrap();
        }
    };
    seed_history(
        &bob.runtime,
        &[(
            S,
            "bob-1",
            1001,
            "user",
            "Bob emeraldteammateplan design",
            2000,
        )],
        &[(S, "Bob local work")],
    );
    seed_history(
        &alice.runtime,
        &[
            (
                T,
                "alice-1",
                1001,
                "assistant",
                "Alice emeraldteammateplan findings",
                2001,
            ),
            (
                U,
                "alice-secret-1",
                1001,
                "assistant",
                "Alice topsecretbeta",
                2002,
            ),
        ],
        &[(T, "Alice shared session"), (U, "Alice private beta")],
    );

    // Alice approves Bob's Ed25519 machine agent key strictly for read-only
    // `history.read:project:<p1>`.
    let bob_agent_out = bob.cli(&["credential", "agent-key"]);
    let bob_agent_pub = bob_agent_out
        .lines()
        .next()
        .unwrap()
        .split_once(": ")
        .unwrap()
        .1
        .trim();
    alice.cli(&[
        "credential",
        "add",
        "--kind",
        "agent",
        "--alg",
        "ed25519",
        "--public-key",
        bob_agent_pub,
        "--label",
        "bob@example.com: Bob Mac (agent)",
        "--grant",
        &format!("history.read:project:{p1}"),
    ]);

    // Bob pins Alice's host descriptor into `project_peers` for `p1`.
    let alice_desc = alice.cli(&["credential", "descriptor"]);
    let alice_desc = alice_desc.trim();
    let alice_key = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(alice_desc.strip_prefix("chd1.").unwrap())
        .unwrap();
    let alice_id = alice.id();
    {
        let conn = rusqlite::Connection::open(bob.runtime.join("authz.db")).unwrap();
        conn.execute(
            "INSERT INTO project_peers(project_id, host_id, host_key, label, added_at)
             VALUES(?1, ?2, ?3, 'Alice MacBook', 1000)",
            rusqlite::params![p1, alice_id, alice_key],
        )
        .unwrap();
    }

    let mut mcp_bob = bob.mcp(S, false, &[]).await;

    // 1. project_sessions returns Bob's S + Alice's T (tagged colleague/shared_peer), NEVER Alice's U.
    let roster = mcp_bob.tool("project_sessions", json!({})).await.unwrap();
    let sessions = roster["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "{roster}");
    let row_t = sessions
        .iter()
        .find(|r| r["session_id"] == T)
        .expect("Alice's shared session T");
    assert_eq!(row_t["local"], false);
    assert_eq!(row_t["owner"], "colleague");
    assert_eq!(row_t["shared_peer"], true);
    assert_eq!(row_t["title"], "Alice shared session");
    assert!(!sessions.iter().any(|r| r["session_id"] == U));

    // 2. project_session_read reads Alice's T and refuses Alice's private Beta U.
    let read_t = mcp_bob
        .tool("project_session_read", json!({"session_id": T}))
        .await
        .unwrap();
    assert_eq!(read_t["owner"], "colleague");
    assert_eq!(read_t["shared_peer"], true);
    // The running stub may have already ingested its startup turn before the fixture.
    assert!(read_t["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["text"] == "Alice emeraldteammateplan findings"));
    assert!(mcp_bob
        .tool("project_session_read", json!({"session_id": U}))
        .await
        .is_err());

    // 3. project_session_search finds matches on both Bob's and Alice's hosts, never Alice's Beta U.
    let search = mcp_bob
        .tool(
            "project_session_search",
            json!({"query": "emeraldteammateplan"}),
        )
        .await
        .unwrap();
    let hit_sids: Vec<&str> = search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["session_id"].as_str().unwrap())
        .collect();
    assert!(hit_sids.contains(&S), "{search}");
    assert!(hit_sids.contains(&T), "{search}");
    let alice_hit = search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["session_id"] == T)
        .unwrap();
    assert_eq!(alice_hit["owner"], "colleague");
    assert_eq!(alice_hit["shared_peer"], true);

    let secret_search = mcp_bob
        .tool("project_session_search", json!({"query": "topsecretbeta"}))
        .await
        .unwrap();
    assert_eq!(secret_search["hits"], json!([]));

    // A project search pin is not a messaging pin. Even after Bob pins the
    // session explicitly, Alice's read-only grant must still refuse delivery.
    let before = mcp_bob.tool("sessions_list", json!({})).await.unwrap();
    assert!(!before["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["session_id"] == T));
    bob.pair_peer(alice_desc, T);
    let pinned = mcp_bob.tool("sessions_list", json!({})).await.unwrap();
    assert!(pinned["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["session_id"] == T && row["pinned_peer"] == true));
    let refused = mcp_bob
        .send_message(T, "read-only check", "readonly", None)
        .await
        .unwrap_err();
    assert!(refused.contains("refused"), "{refused}");
    assert_eq!(alice.authz_count("SELECT COUNT(*) FROM agent_inbox"), 0);

    // 4. Revoking Bob's project grant on Alice's host cuts off access immediately.
    alice.authz_sql(&format!(
        "UPDATE grants SET revoked_at = 1 WHERE session_id = 'project:{p1}';"
    ));
    let after_revoke = mcp_bob.tool("project_sessions", json!({})).await.unwrap();
    assert_eq!(after_revoke["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(after_revoke["sessions"][0]["session_id"], S);
    assert!(mcp_bob
        .tool("project_session_read", json!({"session_id": T}))
        .await
        .is_err());
}

// ------------------------------------------------------------------- turn --

struct Turn {
    _child: OwnedChild,
    log: std::path::PathBuf,
}

impl Turn {
    async fn start(binary: &str, root: &Path, port: u16) -> Self {
        let log = root.join("coturn.log");
        let child = std::process::Command::new(binary)
            .args([
                "-n",
                "-v",
                "--listening-ip=127.0.0.1",
                "--relay-ip=127.0.0.1",
                &format!("--listening-port={port}"),
                "--lt-cred-mech",
                &format!("--user={TURN_USER}:{TURN_PASS}"),
                "--realm=loopback",
                "--allow-loopback-peers",
                "--no-tls",
                "--no-dtls",
                "--no-tcp-relay",
                "--min-port=50000",
                "--max-port=50100",
                "--no-cli",
                &format!("--pidfile={}", root.join("turnserver.pid").display()),
                &format!("--userdb={}", root.join("turndb").display()),
                "--log-file=stdout",
                "--simple-log",
            ])
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let child = OwnedChild(child);
        wait_until("coturn listening", 20, || {
            std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("Relay ports initialization done")
        })
        .await;
        Self { _child: child, log }
    }
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
