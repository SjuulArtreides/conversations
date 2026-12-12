//! Store and admission tests over real SQLite files in a private directory.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};

use super::dispatch::{begin, decide, Decision};
use super::envelope::test_signing::Signer;
use super::envelope::Alg;
use super::envelope::Cap;
use super::store::{Grant, Kind, Store};
use super::*;

const SESSION: &str = "3f1d2c9e-6f2a-4a53-9a0c-0c6d6f1d9b11";
const JTI: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn paired_message_operations_require_the_current_source_machine() {
    let dir = private_dir();
    let agent = Signer::new();
    let machine = Signer::new();
    let host = enroll(
        dir.path(),
        "owner",
        &agent,
        &[&format!("session.write:{SESSION}")],
    )
    .unwrap();
    let now = store::now_secs();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: "/work".into(),
                resume_id: None,
                launcher: Default::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    let message = |source_host: &str| {
        let args = serde_json::json!({"session":SESSION,"source":SESSION,"source_host":source_host,"text":"hello","reply_to":null});
        let jti = uuid::Uuid::new_v4().simple().to_string();
        let payload = agent.op_payload(
            &host,
            "agent.paired.message",
            SESSION,
            &args.to_string(),
            &jti,
            now,
            now + 60,
        );
        decide(dir.path(), &agent.sign_bytes(payload.as_bytes()), now).unwrap()
    };
    assert!(matches!(message(&machine.kid), Decision::Refused(_)));
    store
        .pair_machine(&machine.public, &agent.public, "machine", now)
        .unwrap();
    assert!(matches!(message(&host), Decision::Refused(_)));
    let Decision::Execute(admitted) = message(&machine.kid) else {
        panic!("paired message was refused");
    };
    let guest = Signer::new();
    enroll(
        dir.path(),
        "agent",
        &guest,
        &[&format!("session.write:{SESSION}")],
    )
    .unwrap();
    assert!(store
        .with_paired_source(SESSION, &machine.kid, &machine.public, || Ok(()))
        .unwrap_err()
        .to_string()
        .contains("Tell the human"));
    assert!(matches!(message(&machine.kid), Decision::Refused(_)));
    assert!(store
        .inbox_admit(&admitted, SESSION, &machine.kid, "hello", None, now)
        .is_err());
    store.revoke_credential(&guest.kid, now).unwrap();
    store
        .with_paired_source(SESSION, &machine.kid, &machine.public, || Ok(()))
        .unwrap();
    store.unpair_machine(&machine.kid, now).unwrap();
    assert!(store
        .inbox_admit(&admitted, SESSION, &machine.kid, "hello", None, now)
        .is_err());
}

#[test]
fn paired_agent_start_requires_a_currently_paired_source_machine() {
    let dir = private_dir();
    // The target's agent key (used here as the host's owner cred so pairing has an
    // owner to install credentials against) and a would-be source machine.
    let owner = Signer::new();
    let machine_identity = Signer::new();
    let machine_agent = Signer::new();
    let host = enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    let now = store::now_secs();
    let child = "5e1aeb93-5aba-419e-8856-a7c721406279";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1001";
    let start = |source_host: &str, jti: &str, session: &str| {
        let args = serde_json::json!({
            "session": session,
            "source": source,
            "source_host": source_host,
            "agent": "claude",
            "brief": "write a poem",
            "idem": "poem-1",
        });
        let payload = machine_agent.op_payload(
            &host,
            "agent.paired.start",
            session,
            &args.to_string(),
            jti,
            now,
            now + 60,
        );
        decide(
            dir.path(),
            &machine_agent.sign_bytes(payload.as_bytes()),
            now,
        )
        .unwrap()
    };
    let jti = |n: u8| {
        format!(
            "{n:02x}{}",
            "00000000000000000000000000000000".get(2..).unwrap()
        )
    };
    // A KNOWN but UNPAIRED credential on the same host: enrolled with the
    // full-control owner caps so the ordinary admission path would admit it,
    // but the paired-machines check still refuses. An unknown signer would be
    // refused anyway by `credential_allows`, so without this enrollment the
    // test would pass even with the pairing check removed.
    enroll(
        dir.path(),
        "owner",
        &machine_agent,
        &["session.start", "session.write"],
    )
    .unwrap();
    assert!(matches!(
        start(&machine_identity.kid, &jti(1), child),
        Decision::Refused(_)
    ));
    // Pair the machine: machine_identity.public becomes its host key and
    // machine_agent.public its agent key.
    Store::open(dir.path())
        .unwrap()
        .pair_machine(
            &machine_identity.public,
            &machine_agent.public,
            "other",
            now,
        )
        .unwrap();
    // A paired source claiming the wrong host id is refused.
    assert!(matches!(
        start(&owner.kid, &jti(2), child),
        Decision::Refused(_)
    ));
    // The real paired source is admitted.
    let Decision::Execute(admitted) = start(&machine_identity.kid, &jti(3), child) else {
        panic!("paired start was refused");
    };
    // The same child session id cannot start twice.
    assert!(matches!(
        start(&machine_identity.kid, &jti(4), child),
        Decision::Refused(_)
    ));
    // Unpairing stops further starts.
    Store::open(dir.path())
        .unwrap()
        .unpair_machine(&machine_identity.kid, now)
        .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    assert!(store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE cred_id=?1 AND cap='session.start' AND revoked_at IS NULL)",
        [&machine_agent.kid],
        |row| row.get::<_, bool>(0),
    ).unwrap(), "the independent grant must survive unpairing");
    assert_eq!(
        store.begin(&admitted, now).unwrap(),
        Some("only a currently paired machine may start a session here")
    );
    assert!(matches!(
        start(&machine_identity.kid, &jti(3), child),
        Decision::Refused(_)
    ));
    let fresh_child = "5e1aeb93-5aba-419e-8856-a7c721406280";
    assert!(matches!(
        start(&machine_identity.kid, &jti(5), fresh_child),
        Decision::Refused(_)
    ));
    store
        .pair_machine(
            &machine_identity.public,
            &machine_agent.public,
            "other",
            now,
        )
        .unwrap();
    let effect = store
        .with_current_authority(&admitted, now, &[], || ())
        .unwrap();
    assert!(
        effect.is_none(),
        "re-pairing must not revive an admitted start"
    );
}

#[test]
fn expired_preflight_outcome_requires_original_start_kind_and_origin() {
    let dir = private_dir();
    let signer = Signer::new();
    let machine = Signer::new();
    let host = enroll(dir.path(), "owner", &signer, &["session.start"]).unwrap();
    let now = store::now_secs();
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1003";
    let different_source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1004";
    let mut store = Store::open(dir.path()).unwrap();
    store
        .pair_machine(&machine.public, &signer.public, "machine", now)
        .unwrap();
    let sign = |kind: &str, args: serde_json::Value, time, expiry| {
        let jti = uuid::Uuid::new_v4().simple().to_string();
        let payload =
            signer.op_payload(&host, kind, SESSION, &args.to_string(), &jti, time, expiry);
        signer.sign_bytes(payload.as_bytes())
    };
    let frame = sign(
        "agent.paired.start",
        serde_json::json!({
            "session": SESSION, "source": source, "source_host": machine.kid,
            "agent": "claude", "launcher": null, "brief": "preflight", "idem": "original"
        }),
        now,
        now + 5,
    );
    let Decision::Execute(start) = decide(dir.path(), &frame, now).unwrap() else {
        panic!("preflight start was not admitted");
    };
    dispatch::finish(
        dir.path(),
        &start,
        &Err(anyhow::anyhow!("invalid working directory")),
    )
    .unwrap();
    let lookup = |source: &str, idem: &str| {
        let time = now + 6;
        let frame = sign(
            "agent.paired.start.outcome",
            serde_json::json!({
                "session": SESSION, "source": source, "source_host": machine.kid, "idem": idem,
                "start_sha256": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&start.payload_sha256),
            }),
            time,
            time + 60,
        );
        decide(dir.path(), &frame, time).unwrap()
    };
    assert!(matches!(
        lookup(source, "original"),
        Decision::PairedStartOutcome(_, "failed")
    ));
    assert!(matches!(
        lookup(different_source, "original"),
        Decision::PairedStartOutcome(_, "uncertain")
    ));
    assert!(matches!(
        lookup(source, "different"),
        Decision::PairedStartOutcome(_, "uncertain")
    ));
    store
        .conn
        .execute(
            "UPDATE paired_start_admissions SET kind='session.start'",
            [],
        )
        .unwrap();
    assert!(matches!(
        lookup(source, "original"),
        Decision::PairedStartOutcome(_, "uncertain")
    ));
    store
        .unpair_machine(&machine.kid, now + 6)
        .unwrap()
        .unwrap();
    assert!(store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE cred_id=?1 AND cap='session.start' AND revoked_at IS NULL)",
        [&signer.kid], |row| row.get::<_, bool>(0),
    ).unwrap());
    assert!(matches!(lookup(source, "original"), Decision::Refused(_)));
}

#[test]
fn paired_agent_end_requires_the_source_that_started_the_child() {
    let dir = private_dir();
    let owner = Signer::new();
    let machine_identity = Signer::new();
    let machine_agent = Signer::new();
    let host = enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    let now = store::now_secs();
    let child = "5e1aeb93-5aba-419e-8856-a7c721406283";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1003";
    Store::open(dir.path())
        .unwrap()
        .pair_machine(
            &machine_identity.public,
            &machine_agent.public,
            "other",
            now,
        )
        .unwrap();
    // The authority recheck on an end requires the child session to exist in
    // the sessions table AND the paired reservation to have been CONFIRMED by
    // a successful launch. Insert the local session first (so the reservation
    // transaction does not refuse on the collision check), then reserve and
    // confirm — mirroring what the real launch path does.
    Store::open(dir.path())
        .unwrap()
        .insert_session(
            &sessions::LocalSession {
                session_id: child.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: "/tmp".into(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    // The reservation collision check refuses any (source_session, idem) whose
    // child already exists locally. Backdate the reservation by writing it
    // directly so the test can exercise a confirmed paired start on an already
    // registered session.
    {
        let store = Store::open(dir.path()).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO paired_session_starts(source_host, source_session, idem, child_session_id, agent, cwd, admitted_at, state, confirmed_at)
                 VALUES(?1,?2,'idem',?3,'claude','/tmp',?4,'started',?4)",
                rusqlite::params![&machine_identity.kid, source, child, now],
            )
            .unwrap();
    }
    let end = |signer: &Signer, source_host: &str, source_sess: &str, jti: &str| {
        let args = serde_json::json!({
            "session": child,
            "source": source_sess,
            "source_host": source_host,
        });
        let payload = signer.op_payload(
            &host,
            "agent.paired.end",
            child,
            &args.to_string(),
            jti,
            now,
            now + 60,
        );
        decide(dir.path(), &signer.sign_bytes(payload.as_bytes()), now).unwrap()
    };
    let jti = |n: u8| {
        format!(
            "{n:02x}{}",
            "00000000000000000000000000000000".get(2..).unwrap()
        )
    };
    // Unpaired owner credential has no paired-end authority.
    assert!(matches!(
        end(&owner, &machine_identity.kid, source, &jti(1)),
        Decision::Refused(_)
    ));
    // The paired machine claiming the wrong source session is refused.
    let other_source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1004";
    assert!(matches!(
        end(&machine_agent, &machine_identity.kid, other_source, &jti(2)),
        Decision::Refused(_)
    ));
    // The real originator is admitted.
    let Decision::Execute(admitted) = end(&machine_agent, &machine_identity.kid, source, &jti(3))
    else {
        panic!("paired end was refused for the real originator");
    };
    let guest = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &guest,
        &[&format!("session.write:{child}")],
    )
    .unwrap();
    assert_eq!(
        Store::open(dir.path())
            .unwrap()
            .begin(&admitted, now)
            .unwrap(),
        Some("recipient session allows guest typing")
    );
    assert!(
        Store::open(dir.path())
            .unwrap()
            .with_current_authority(&admitted, now, &[], || ())
            .unwrap()
            .is_none(),
        "a guest writer added after admission must block end delivery"
    );
    assert!(matches!(
        end(&machine_agent, &machine_identity.kid, source, &jti(3)),
        Decision::Refused(_)
    ));
    // After unpair the same originator is refused again.
    Store::open(dir.path())
        .unwrap()
        .unpair_machine(&machine_identity.kid, now)
        .unwrap();
    assert!(matches!(
        end(&machine_agent, &machine_identity.kid, source, &jti(4)),
        Decision::Refused(_)
    ));
}

#[test]
fn host_trusted_browser_and_delegation_do_not_act_as_paired_machines() {
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    let dir = private_dir();
    let machine_identity = Signer::new();
    let machine_agent = Signer::new();
    let now = store::now_secs();
    let rng = ring::rand::SystemRandom::new();
    let signing_key = || {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap()
    };
    let browser = signing_key();
    let delegate = signing_key();
    let (browser_id, host) = enroll_from_cli(
        dir.path(),
        "owner",
        "es256",
        &STANDARD.encode(browser.public_key().as_ref()),
        "host-trusted browser",
        &["session.start".into(), "session.write".into()],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .pair_machine(
            &machine_identity.public,
            &machine_agent.public,
            "source machine",
            now,
        )
        .unwrap();
    let delegated_key = delegate.public_key().as_ref();
    let delegation = "00112233445566778899aabbccddeeff";
    store.conn.execute(
        "INSERT INTO delegations(dlg_id, parent_cred, browser_kid, browser_pub, alg, caps, issued_at, not_after)
         VALUES(?1,?2,?3,?4,'es256','session.start,session.write',?5,?6)",
        rusqlite::params![delegation, browser_id, envelope::key_id(delegated_key), delegated_key, now, now + 60],
    ).unwrap();
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c2003";
    let child = "5e1aeb93-5aba-419e-8856-a7c721406284";
    let new_child = "5e1aeb93-5aba-419e-8856-a7c721406285";
    let session = sessions::LocalSession {
        session_id: child.into(),
        agent: conversations_core::AgentKind::Claude,
        cwd: "/tmp".into(),
        resume_id: None,
        launcher: Default::default(),
        adk_statusline: false,
    };
    store
        .claim_paired_start(
            &machine_identity.kid,
            source,
            "browser-check",
            &session,
            None,
            now,
        )
        .unwrap()
        .unwrap();
    store.paired_start_confirm(child, now).unwrap();
    for (pair, dlg) in [(&browser, None), (&delegate, Some(delegation))] {
        for (operation, target) in [
            ("agent.paired.start", new_child),
            ("agent.paired.end", child),
        ] {
            let mut args = serde_json::json!({
                "source_host": machine_identity.kid, "source": source, "session": target,
            });
            if operation == "agent.paired.start" {
                args["agent"] = "claude".into();
                args["brief"] = "test the browser authority".into();
                args["idem"] = "browser-cannot-start".into();
            }
            let kid = envelope::key_id(pair.public_key().as_ref());
            let payload = serde_json::json!({
                "v": 1, "typ": "op", "aud": host, "kid": kid, "dlg": dlg, "op": operation,
                "sess": target, "jti": uuid::Uuid::new_v4().simple().to_string(),
                "iat": now, "exp": now + 60, "args": args,
            });
            let payload = serde_json::to_vec(&payload).unwrap();
            let mut message = envelope::DOMAIN_OP.to_vec();
            message.extend_from_slice(&payload);
            let frame = envelope::SignedFrame {
                payload,
                sig: pair.sign(&rng, &message).unwrap().as_ref().to_vec(),
                kid,
            };
            let decision = decide(dir.path(), &frame, now).unwrap();
            assert!(
                matches!(decision, Decision::Refused(ref reason) if reason.contains("only a currently paired machine")),
                "{operation} with delegation {dlg:?}: {decision:?}",
            );
        }
    }
}

#[test]
fn paired_agent_end_refuses_a_pending_or_failed_reservation() {
    let dir = private_dir();
    let owner = Signer::new();
    let machine_identity = Signer::new();
    let machine_agent = Signer::new();
    let host = enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    let now = store::now_secs();
    let child_pending = "5e1aeb93-5aba-419e-8856-a7c721406290";
    let child_failed = "5e1aeb93-5aba-419e-8856-a7c721406291";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c2003";
    Store::open(dir.path())
        .unwrap()
        .pair_machine(
            &machine_identity.public,
            &machine_agent.public,
            "other",
            now,
        )
        .unwrap();
    // Two sessions exist locally — one with a pending paired reservation, one
    // with a failed one. Neither reservation confirms a started paired start,
    // so the paired-end authority must refuse both.
    for (child, state) in [(child_pending, "pending"), (child_failed, "failed")] {
        Store::open(dir.path())
            .unwrap()
            .insert_session(
                &sessions::LocalSession {
                    session_id: child.into(),
                    agent: conversations_core::AgentKind::Claude,
                    cwd: "/tmp".into(),
                    resume_id: None,
                    launcher: conversations_core::AgentLauncher::default(),
                    adk_statusline: false,
                },
                "signed_start",
            )
            .unwrap();
        let store = Store::open(dir.path()).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO paired_session_starts(source_host, source_session, idem, child_session_id, agent, cwd, admitted_at, state)
                 VALUES(?1,?2,?3,?4,'claude','/tmp',?5,?6)",
                rusqlite::params![&machine_identity.kid, source, state, child, now, state],
            )
            .unwrap();
    }
    let end = |child: &str, jti: &str| {
        let args = serde_json::json!({
            "session": child,
            "source": source,
            "source_host": machine_identity.kid,
        });
        let payload = machine_agent.op_payload(
            &host,
            "agent.paired.end",
            child,
            &args.to_string(),
            jti,
            now,
            now + 60,
        );
        decide(
            dir.path(),
            &machine_agent.sign_bytes(payload.as_bytes()),
            now,
        )
        .unwrap()
    };
    assert!(matches!(
        end(child_pending, "77777777777777777777777777777777"),
        Decision::Refused(_)
    ));
    assert!(matches!(
        end(child_failed, "88888888888888888888888888888888"),
        Decision::Refused(_)
    ));
}

#[test]
fn migration_requires_source_read_and_destination_creation_authority_on_every_chunk() {
    use conversations_core::migration::{MigrationImport, MigrationManifest};
    let dir = private_dir();
    let owner = Signer::new();
    let reader = Signer::new();
    let host = enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    enroll(
        dir.path(),
        "owner",
        &reader,
        &[&format!("history.read:{SESSION}")],
    )
    .unwrap();
    let local = sessions::LocalSession {
        session_id: SESSION.into(),
        agent: conversations_core::AgentKind::Claude,
        cwd: "/local".into(),
        resume_id: Some(SESSION.into()),
        launcher: conversations_core::AgentLauncher::default(),
        adk_statusline: false,
    };
    Store::open(dir.path())
        .unwrap()
        .insert_session(&local, "adopted")
        .unwrap();
    let transfer = uuid::Uuid::new_v4().to_string();
    let now = store::now_secs();
    let read_args =
        serde_json::json!({"session":SESSION,"transfer":transfer,"offset":0}).to_string();
    let frame = |signer: &Signer, op: &str, scope: &str, args: &str, jti: &str| {
        signer.sign_bytes(
            signer
                .op_payload(&host, op, scope, args, jti, now, now + 60)
                .as_bytes(),
        )
    };
    assert!(matches!(
        decide(
            dir.path(),
            &frame(&reader, "migration.export", SESSION, &read_args, JTI),
            now
        )
        .unwrap(),
        Decision::Execute(_)
    ));
    assert!(matches!(
        decide(
            dir.path(),
            &frame(&owner, "migration.export", SESSION, &read_args, JTI),
            now
        )
        .unwrap(),
        Decision::Refused(_)
    ));
    let input = MigrationImport {
        transfer,
        destination: uuid::Uuid::new_v4().to_string(),
        cwd: "/destination".into(),
        manifest: MigrationManifest {
            agent: conversations_core::AgentKind::Claude,
            native_id: SESSION.into(),
            title: "Copy".into(),
            size: 3,
            sha256: base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(ring::digest::digest(&ring::digest::SHA256, b"abc")),
        },
        offset: 0,
        b64: "YWJj".into(),
    };
    let args = serde_json::to_string(&input).unwrap();
    assert!(matches!(
        decide(
            dir.path(),
            &frame(
                &reader,
                "migration.import",
                "host",
                &args,
                "11111111111111111111111111111111"
            ),
            now
        )
        .unwrap(),
        Decision::Refused(_)
    ));
    // Multiple import chunks use session.start authority without becoming duplicate starts.
    for jti in [
        "22222222222222222222222222222222",
        "33333333333333333333333333333333",
    ] {
        let Decision::Execute(op) = decide(
            dir.path(),
            &frame(&owner, "migration.import", "host", &args, jti),
            now,
        )
        .unwrap() else {
            panic!("owner import denied")
        };
        begin(dir.path(), &op).unwrap();
    }
    // A grant removed after admission cannot write the next chunk.
    let Decision::Execute(op) = decide(
        dir.path(),
        &frame(
            &owner,
            "migration.import",
            "host",
            &args,
            "44444444444444444444444444444444",
        ),
        now,
    )
    .unwrap() else {
        panic!()
    };
    let db = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
    db.execute(
        "UPDATE grants SET revoked_at=?1 WHERE cred_id=?2 AND cap='session.start'",
        rusqlite::params![now, owner.kid],
    )
    .unwrap();
    assert!(begin(dir.path(), &op).is_err());
    assert!(Store::open(dir.path())
        .unwrap()
        .session(&input.destination)
        .unwrap()
        .is_none());
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn enroll(dir: &Path, kind: &str, signer: &Signer, grants: &[&str]) -> Result<String> {
    enroll_from_cli(
        dir,
        kind,
        "ed25519",
        &STANDARD.encode(&signer.public),
        "test key",
        &grants.iter().map(|g| g.to_string()).collect::<Vec<_>>(),
    )
    .map(|(_, host_id)| host_id)
}

fn start(dir: &Path, signer: &Signer, jti: &str) -> super::dispatch::Decision {
    let host_id = host_id(dir).unwrap();
    let now = store::now_secs();
    let payload = signer.start_payload(&host_id, SESSION, "claude", jti, now, now + 60);
    decide(dir, &signer.sign_bytes(payload.as_bytes()), now).unwrap()
}

/// Probe SQLite's shared database lock from a separate process. Taking this
/// exclusive lock would let another SQLite process conclude it is the last
/// connection and remove WAL/SHM files still in use by the first process.
#[test]
fn database_lock_probe_subprocess() {
    use std::os::fd::AsRawFd;
    let Some(path) = std::env::var_os("CONVERSATIONS_TEST_LOCK_PROBE") else {
        return;
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    // SAFETY: zero is a valid initial representation for this POD lock descriptor.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock.l_start = 0x4000_0002; // SQLite SHARED_FIRST (PENDING_BYTE + 2).
    lock.l_len = 510; // SQLite SHARED_SIZE.
                      // SAFETY: file is open and lock points to a valid descriptor for F_SETLK.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) };
    assert_eq!(
        result, -1,
        "another connection lost its SQLite database lock"
    );
    assert!(matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EACCES | libc::EAGAIN)
    ));
}

#[test]
fn opening_private_database_preserves_other_connections_locks() {
    let dir = private_dir();
    let writer = store::open_private(dir.path(), "history.db").unwrap();
    writer.execute_batch("CREATE TABLE test(value TEXT); BEGIN IMMEDIATE; INSERT INTO test VALUES('uncommitted');").unwrap();
    let probe = |stage: &str| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::local_host::authz::tests::database_lock_probe_subprocess",
                "--nocapture",
            ])
            .env(
                "CONVERSATIONS_TEST_LOCK_PROBE",
                dir.path().join("history.db"),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{stage}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    probe("before second open");
    let reader = store::open_private(dir.path(), "history.db").unwrap();
    probe("after second open");
    drop(reader);
    probe("after second close");
    writer.execute_batch("COMMIT").unwrap();
    assert_eq!(
        writer
            .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
}

#[test]
fn database_is_private_and_host_identity_persists() {
    let dir = private_dir();
    let first = host_id(dir.path()).unwrap();
    assert_eq!(
        host_id(dir.path()).unwrap(),
        first,
        "identity must be stable across opens"
    );
    assert_eq!(first.len(), 43);
    let signer = Signer::new();
    enroll(dir.path(), "owner", &signer, &["session.start"]).unwrap();
    for name in ["authz.db", "authz.db-wal", "authz.db-shm"] {
        let path = dir.path().join(name);
        if let Ok(meta) = std::fs::metadata(&path) {
            assert_eq!(
                meta.mode() & 0o077,
                0,
                "{name} must be owner-only, mode {:o}",
                meta.mode()
            );
        }
    }
    assert_eq!(
        std::fs::metadata(dir.path().join("authz.db"))
            .unwrap()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn an_initialized_store_and_identity_do_not_need_the_database_writer_lock() {
    let dir = private_dir();
    let mut writer = Store::open(dir.path()).unwrap();
    let identity = writer.host_id().unwrap();
    let public = writer.host_public_key().unwrap();
    // Another CLI process may be changing grants. Opening the initialized
    // database and signing a reply must remain read-only while it owns WAL's
    // writer slot; authorization changes still use their own transactions.
    writer
        .connection()
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();
    let mut reader = Store::open(dir.path()).unwrap();
    assert_eq!(reader.host_id().unwrap(), identity);
    let signature = reader.host_sign(b"host reply").unwrap();
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(b"host reply", &signature)
        .unwrap();
    writer.connection().execute_batch("ROLLBACK").unwrap();
}

#[test]
fn concurrent_first_opens_share_one_initialized_identity() {
    let dir = private_dir();
    let barrier = std::sync::Barrier::new(4);
    let identities = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    Store::open(dir.path()).unwrap().host_id().unwrap()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(identities.iter().all(|id| id == &identities[0]));
}

#[test]
fn v10_upgrade_adds_model_without_changing_host_identity() {
    let dir = private_dir();
    let mut previous = Store::open(dir.path()).unwrap();
    let identity = previous.host_id().unwrap();
    previous
        .connection()
        .execute_batch("ALTER TABLE sessions DROP COLUMN handoff_model; PRAGMA user_version = 10;")
        .unwrap();
    drop(previous);
    let mut upgraded = Store::open(dir.path()).unwrap();
    assert_eq!(upgraded.host_id().unwrap(), identity);
    let count: i64 = upgraded
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'handoff_model'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn legacy_schemas_preserve_identity_and_add_restore_intent() {
    // v9 was the private-channel candidate before canonical restore intent.
    for version in [7, 9] {
        let dir = private_dir();
        let mut previous = Store::open(dir.path()).unwrap();
        let identity = previous.host_id().unwrap();
        previous
            .insert_session(
                &sessions::LocalSession {
                    session_id: SESSION.into(),
                    agent: conversations_core::AgentKind::Claude,
                    cwd: "/work".into(),
                    resume_id: Some(SESSION.into()),
                    launcher: conversations_core::AgentLauncher::default(),
                    adk_statusline: false,
                },
                "adopted",
            )
            .unwrap();
        // Both versions have canonical records but no restore-intent tables.
        previous
            .connection()
            .execute_batch("DROP TABLE local_restore; DROP TABLE local_restore_imports;")
            .unwrap();
        previous
            .connection()
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(previous);

        let mut upgraded = Store::open(dir.path()).unwrap();
        assert_eq!(upgraded.host_id().unwrap(), identity);
        upgraded
            .connection()
            .execute(
                "INSERT INTO local_restore(session_id, server) VALUES(?1, 'https://example.test')",
                [SESSION],
            )
            .unwrap();
        upgraded
            .connection()
            .execute(
                "INSERT INTO local_restore_imports(server) VALUES('https://example.test')",
                [],
            )
            .unwrap();
        drop(upgraded);
        let reopened = Store::open(dir.path()).unwrap();
        let cwd: String = reopened
            .connection()
            .query_row(
                "SELECT s.cwd FROM local_restore r JOIN sessions s USING(session_id)
                 JOIN local_restore_imports i USING(server) WHERE r.session_id = ?1",
                [SESSION],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cwd, "/work");
    }
}

#[test]
fn refuses_a_group_accessible_runtime_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
    assert!(Store::open(dir.path()).is_err());
}

#[test]
fn enrollment_rules_are_enforced_locally() {
    let dir = private_dir();
    let agent = Signer::new();
    // an agent key may never be approved with a session-creating capability
    assert!(enroll(dir.path(), "agent", &agent, &["session.start"]).is_err());
    assert!(enroll(
        dir.path(),
        "agent",
        &agent,
        &[
            "session.write:3f1d2c9e-6f2a-4a53-9a0c-0c6d6f1d9b11",
            "session.reopen"
        ]
    )
    .is_err());
    // closed capability set and valid key material
    assert!(enroll(dir.path(), "owner", &agent, &["session.erase"]).is_err());
    assert!(enroll(
        dir.path(),
        "owner",
        &agent,
        &["session.start:3f1d2c9e-6f2a-4a53-9a0c-0c6d6f1d9b11"]
    )
    .is_err());
    assert!(enroll(dir.path(), "root", &agent, &["session.start"]).is_err());
    let mut store = Store::open(dir.path()).unwrap();
    assert!(store
        .enroll(
            Kind::Owner,
            Alg::Ed25519,
            &[1, 2, 3],
            "x",
            &[Grant::parse("session.start").unwrap()]
        )
        .is_err());
    drop(store);
    // a valid enrollment succeeds once; re-enrolling the same key is refused
    enroll(
        dir.path(),
        "agent",
        &agent,
        &["session.write:3f1d2c9e-6f2a-4a53-9a0c-0c6d6f1d9b11"],
    )
    .unwrap();
    assert!(enroll(dir.path(), "agent", &agent, &["history.read"]).is_err());
}

#[test]
fn only_an_enrolled_owner_with_a_start_grant_is_admitted() {
    let dir = private_dir();
    let owner = Signer::new();
    let agent = Signer::new();
    let reader = Signer::new();
    let stranger = Signer::new();
    enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    enroll(
        dir.path(),
        "agent",
        &agent,
        &["session.write:3f1d2c9e-6f2a-4a53-9a0c-0c6d6f1d9b11"],
    )
    .unwrap();
    enroll(dir.path(), "owner", &reader, &["history.read"]).unwrap();

    assert!(matches!(
        start(dir.path(), &owner, JTI),
        Decision::Execute(_)
    ));
    for (who, name) in [
        (&agent, "agent"),
        (&reader, "owner without start grant"),
        (&stranger, "unenrolled"),
    ] {
        let decision = start(dir.path(), who, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert!(
            matches!(decision, Decision::Refused(_)),
            "{name}: {decision:?}"
        );
    }

    // Even a grant row injected straight into the database (which the product
    // never does) cannot give an agent key session creation.
    let store = Store::open(dir.path()).unwrap();
    store
        .connection()
        .execute(
            "INSERT OR REPLACE INTO grants(cred_id, session_id, cap, granted_at) VALUES(?1, '*', 'session.start', 1)",
            [&agent.kid],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE credentials SET ceiling = ceiling || ',session.start' WHERE cred_id = ?1",
            [&agent.kid],
        )
        .unwrap();
    drop(store);
    match start(dir.path(), &agent, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb") {
        Decision::Refused(reason) => assert!(reason.contains("cannot create sessions"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn journal_survives_restart_and_crash_recovery_never_replays() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();

    // Keep the original signed bytes for replay: rebuilding the envelope after
    // a clock tick changes iat/exp and is correctly rejected as a payload mismatch.
    let host = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let first_frame = owner.sign_bytes(
        owner
            .start_payload(&host, SESSION, "claude", JTI, now, now + 60)
            .as_bytes(),
    );
    // 1. admitted, effect never started (crash right after admission)
    let Decision::Execute(first) = decide(dir.path(), &first_frame, now).unwrap() else {
        panic!()
    };
    // 2. dispatching (crash somewhere around the effect)
    let second_jti = "ffffffffffffffffffffffffffffffff";
    let other_session = "5e1aeb93-5aba-419e-8856-a7c721406279";
    let host = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let payload = owner.start_payload(&host, other_session, "claude", second_jti, now, now + 60);
    let Decision::Execute(second) =
        decide(dir.path(), &owner.sign_bytes(payload.as_bytes()), now).unwrap()
    else {
        panic!()
    };
    begin(dir.path(), &second).unwrap();

    // "restart": every Store is dropped and reopened; recovery runs once.
    assert_eq!(recover(dir.path()).unwrap(), 2);
    match decide(dir.path(), &first_frame, now + 1).unwrap() {
        Decision::Replay { state, result, .. } => {
            assert_eq!(state, "failed");
            assert_eq!(result.as_deref(), Some("not_started_after_restart"));
        }
        other => panic!("{other:?}"),
    }
    match decide(dir.path(), &owner.sign_bytes(payload.as_bytes()), now).unwrap() {
        Decision::Replay { state, .. } => assert_eq!(state, "uncertain"),
        other => panic!("{other:?}"),
    }
    assert_ne!(first.op.session_id(), second.op.session_id());

    // a second start for an already-started session is refused outright
    let again = owner.start_payload(
        &host,
        other_session,
        "claude",
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        now,
        now + 60,
    );
    assert!(matches!(
        decide(dir.path(), &owner.sign_bytes(again.as_bytes()), now).unwrap(),
        Decision::Refused(reason) if reason.contains("already started")
    ));
    // a start that provably never began (failed) may be re-signed
    assert!(matches!(
        start(dir.path(), &owner, "dddddddddddddddddddddddddddddddd"),
        Decision::Execute(_)
    ));

    // same operation id with different content is a protocol violation
    let host_id = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let other = owner.start_payload(&host_id, SESSION, "codex", JTI, now, now + 60);
    assert!(matches!(
        decide(dir.path(), &owner.sign_bytes(other.as_bytes()), now).unwrap(),
        Decision::Refused(reason) if reason.contains("reused")
    ));
}

#[test]
fn extreme_timestamps_are_refused_not_panicked() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    let host_id = host_id(dir.path()).unwrap();
    for (iat, exp) in [
        (i64::MIN, i64::MAX),
        (i64::MAX, i64::MIN),
        (i64::MAX, i64::MAX),
        (0, 0),
        (-1, 1),
    ] {
        let payload = owner.start_payload(&host_id, SESSION, "claude", JTI, iat, exp);
        let decision = decide(
            dir.path(),
            &owner.sign_bytes(payload.as_bytes()),
            store::now_secs(),
        )
        .unwrap();
        assert!(
            matches!(decision, Decision::Refused(_)),
            "{iat} {exp}: {decision:?}"
        );
    }
}

#[test]
fn a_v6_inbox_upgrades_in_place_and_keeps_its_ids_while_new_signers_get_their_own() {
    let dir = private_dir();
    let (alice, bob) = (Signer::new(), Signer::new());
    let source = "5e1aeb93-5aba-419e-8856-a7c721406279";
    {
        // The v6 layout: inbox keyed by the bare operation id, sends without a
        // check time.
        let conn = store::open_private(dir.path(), "authz.db").unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE agent_inbox(
               message_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, source_session TEXT NOT NULL,
               kid TEXT NOT NULL, text TEXT NOT NULL, reply_to TEXT, signed_exp INTEGER NOT NULL,
               payload_sha256 BLOB NOT NULL, admitted_at INTEGER NOT NULL,
               state TEXT NOT NULL DEFAULT 'queued', state_at INTEGER NOT NULL);
             CREATE TABLE agent_sends(
               source_session TEXT NOT NULL, target_session TEXT NOT NULL, idem TEXT NOT NULL,
               request_sha256 BLOB NOT NULL, attempt INTEGER NOT NULL, message_id TEXT NOT NULL,
               payload BLOB NOT NULL, sig BLOB NOT NULL, kid TEXT NOT NULL, host_id TEXT NOT NULL,
               exp INTEGER NOT NULL, state TEXT NOT NULL, detail TEXT,
               PRIMARY KEY(source_session, target_session, idem));
             INSERT INTO agent_inbox VALUES('{JTI}', '{SESSION}', '{source}', '{}', 'legacy', NULL, 1, x'00', {now}, 'received', {now});
             INSERT INTO agent_sends VALUES('{SESSION}', '{source}', 'k', x'00', 1, '{JTI}', x'00', x'00', 'kid', 'host', 1, 'queued', NULL);
             PRAGMA user_version = 6;",
            alice.kid,
            now = store::now_secs()
        ))
        .unwrap();
    }
    let store = Store::open(dir.path()).unwrap();
    // Nothing lost: the old row keeps the id its agent was shown, and its signer
    // can still ask about it by operation id.
    assert_eq!(
        store.inbox_received(SESSION, JTI).unwrap(),
        Some(("received".into(), source.into()))
    );
    assert_eq!(
        store.inbox_state(&alice.kid, SESSION, JTI, None).unwrap(),
        "received"
    );
    assert_eq!(
        store.inbox_state(&bob.kid, SESSION, JTI, None).unwrap(),
        "absent"
    );
    let sent = store.send_get(SESSION, source, "k").unwrap().unwrap();
    assert_eq!(
        (
            sent.message_id.as_str(),
            sent.state.as_str(),
            sent.checked_at
        ),
        (JTI, "queued", None)
    );
    drop(store);

    // Another signer reusing that operation id is a different message.
    enroll(
        dir.path(),
        "agent",
        &bob,
        &[&format!("session.write:{SESSION}")],
    )
    .unwrap();
    Store::open(dir.path())
        .unwrap()
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: "/work".into(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    let host = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let args = format!(
        r#"{{"session":"{SESSION}","source":"{source}","source_host":"{}","text":"from bob","reply_to":null}}"#,
        bob.kid
    );
    let payload = bob.op_payload(&host, "agent.message", SESSION, &args, JTI, now, now + 60);
    let Decision::Execute(op) =
        decide(dir.path(), &bob.sign_bytes(payload.as_bytes()), now).unwrap()
    else {
        panic!("bob's message was not admitted")
    };
    let mut store = Store::open(dir.path()).unwrap();
    let id = store
        .inbox_admit(&op, source, &bob.kid, "from bob", None, now)
        .unwrap();
    assert_ne!(id, JTI);
    assert_eq!(
        store.inbox_state(&bob.kid, SESSION, JTI, None).unwrap(),
        "queued"
    );
    assert_eq!(
        store.inbox_state(&alice.kid, SESSION, JTI, None).unwrap(),
        "received"
    );
    let texts: Vec<String> = store
        .inbox_deliverable(SESSION, now, 10)
        .unwrap()
        .into_iter()
        .map(|row| row.text)
        .collect();
    assert!(texts.contains(&"from bob".to_owned()), "{texts:?}");
}

/// A database written by the v7 host (signer-scoped inbox, no private channel)
/// upgrades in place: its credentials, grants and journal stay, it gains the
/// challenge table, and its version moves past 7 so a v7 host refuses it
/// instead of opening a schema it does not know. A newer database is refused
/// and left untouched.
#[test]
fn a_v7_database_upgrades_without_loss_and_a_newer_one_is_refused_untouched() {
    let dir = private_dir();
    let signer = Signer::new();
    enroll(dir.path(), "owner", &signer, &["session.start"]).unwrap();
    let identity = host_id(dir.path()).unwrap();
    let issued_at = store::now_secs();
    let payload =
        signer.start_payload(&identity, SESSION, "claude", JTI, issued_at, issued_at + 60);
    let signed = signer.sign_bytes(payload.as_bytes());
    assert!(matches!(
        decide(dir.path(), &signed, issued_at).unwrap(),
        Decision::Execute(_)
    ));
    {
        let conn = store::open_private(dir.path(), "authz.db").unwrap();
        conn.execute_batch(
            "DROP TABLE peer_challenges;
             DROP TABLE session_interactions;
             DROP TRIGGER grant_activated;
             DROP TRIGGER grant_reactivated;
             DROP TABLE grant_epochs;
             ALTER TABLE grants DROP COLUMN epoch;
             ALTER TABLE session_pr_targets DROP COLUMN kid;
             ALTER TABLE session_pr_targets DROP COLUMN dlg;
             ALTER TABLE session_pr_targets DROP COLUMN cap;
             ALTER TABLE session_pr_targets DROP COLUMN epoch;
             PRAGMA user_version = 7;",
        )
        .unwrap();
    }
    let mut store = Store::open(dir.path()).unwrap();
    let now = store::now_secs();
    assert!(store.issue_peer_challenge(now).unwrap().is_some());
    drop(store);
    assert_eq!(host_id(dir.path()).unwrap(), identity);
    let conn = store::open_private(dir.path(), "authz.db").unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert!(version > 7, "a v7 host would open this schema: {version}");
    let kept: (i64, i64, i64) = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM credentials), (SELECT COUNT(*) FROM grants), (SELECT COUNT(*) FROM op_journal)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(kept, (1, 1, 1));
    // Replay the exact signed request, even if migration crossed a clock second.
    drop(conn);
    assert!(matches!(
        decide(dir.path(), &signed, store::now_secs()).unwrap(),
        Decision::Replay { .. }
    ));

    let conn = store::open_private(dir.path(), "authz.db").unwrap();
    conn.pragma_update(None, "user_version", version + 1)
        .unwrap();
    drop(conn);
    let refused = Store::open(dir.path())
        .err()
        .expect("a newer schema opened");
    assert!(refused.to_string().contains("newer host"), "{refused:#}");
    let conn = store::open_private(dir.path(), "authz.db").unwrap();
    let after: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(after, version + 1, "the refusal rewrote the version");
    let credentials: i64 = conn
        .query_row("SELECT COUNT(*) FROM credentials", [], |r| r.get(0))
        .unwrap();
    assert_eq!(credentials, 1);
}

/// The two independently developed v8 schemas must both upgrade without
/// resurrecting consumed work or losing grant cutover history. Simulate their
/// respective absent additions, not merely a smaller user_version number.
#[test]
fn both_v8_schema_branches_preserve_replay_and_authority_on_upgrade() {
    for peer_branch in [false, true] {
        let dir = private_dir();
        let signer = Signer::new();
        enroll(dir.path(), "owner", &signer, &["session.start"]).unwrap();
        let identity = host_id(dir.path()).unwrap();
        let now = store::now_secs();
        let frame = signer.sign_bytes(
            signer
                .start_payload(&identity, SESSION, "claude", JTI, now, now + 60)
                .as_bytes(),
        );
        assert!(matches!(
            decide(dir.path(), &frame, now).unwrap(),
            Decision::Execute(_)
        ));
        let conn = store::open_private(dir.path(), "authz.db").unwrap();
        if peer_branch {
            conn.execute_batch(
                "DROP TRIGGER grant_activated;
                 DROP TRIGGER grant_reactivated;
                 DROP TABLE grant_epochs;
                 ALTER TABLE grants DROP COLUMN epoch;
                 DROP TABLE session_interactions;
                 ALTER TABLE session_pr_targets DROP COLUMN kid;
                 ALTER TABLE session_pr_targets DROP COLUMN dlg;
                 ALTER TABLE session_pr_targets DROP COLUMN cap;
                 ALTER TABLE session_pr_targets DROP COLUMN epoch;",
            )
            .unwrap();
        } else {
            conn.execute_batch("DROP TABLE peer_challenges;").unwrap();
        }
        conn.pragma_update(None, "user_version", 8).unwrap();
        let grants_before: Vec<(String, String, String, i64)> = conn
            .prepare("SELECT cred_id, session_id, cap, granted_at FROM grants ORDER BY cred_id, session_id, cap")
            .unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap().collect::<rusqlite::Result<_>>().unwrap();
        drop(conn);

        let mut upgraded = Store::open(dir.path()).unwrap();
        assert!(upgraded
            .issue_peer_challenge(store::now_secs())
            .unwrap()
            .is_some());
        drop(upgraded);
        assert_eq!(host_id(dir.path()).unwrap(), identity);
        assert!(matches!(
            decide(dir.path(), &frame, now + 1).unwrap(),
            Decision::Replay { .. }
        ));
        let conn = store::open_private(dir.path(), "authz.db").unwrap();
        let grants_after: Vec<(String, String, String, i64)> = conn
            .prepare("SELECT cred_id, session_id, cap, granted_at FROM grants ORDER BY cred_id, session_id, cap")
            .unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(grants_after, grants_before);
        // No timestamp advance: reactivation must still invalidate queued work.
        let before: i64 = conn
            .query_row("SELECT COALESCE(epoch, 0) FROM grants", [], |r| r.get(0))
            .unwrap();
        conn.execute_batch(
            "UPDATE grants SET revoked_at = granted_at; UPDATE grants SET revoked_at = NULL;",
        )
        .unwrap();
        let after: i64 = conn
            .query_row("SELECT epoch FROM grants", [], |r| r.get(0))
            .unwrap();
        assert!(
            after > before,
            "v8 peer branch={peer_branch}: authority epoch reused"
        );
        assert_eq!(
            conn.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0))
                .unwrap(),
            super::store::SCHEMA_VERSION
        );
    }
}

#[test]
fn v14_host_upgrade_keeps_identity_and_makes_key_offers_readable() {
    let dir = private_dir();
    let identity = host_id(dir.path()).unwrap();
    let conn = store::open_private(dir.path(), "authz.db").unwrap();
    conn.execute_batch(
        "ALTER TABLE pending_credentials DROP COLUMN vouch_host_id;
        ALTER TABLE pending_credentials DROP COLUMN vouch_host_key;
        ALTER TABLE credentials DROP COLUMN vouch_host_id;
        ALTER TABLE credentials DROP COLUMN vouch_host_key;",
    )
    .unwrap();
    conn.pragma_update(None, "user_version", 14).unwrap();
    drop(conn);
    let upgraded = Store::open(dir.path()).unwrap();
    assert!(
        matches!(super::passkey::pending(&upgraded).unwrap(), super::passkey::PasskeyResponse::Pending { pending } if pending.is_empty())
    );
    assert_eq!(host_id(dir.path()).unwrap(), identity);
}

#[test]
fn journal_upgrade_indexes_unsettled_starts_and_preserves_restore_decisions() {
    let dir = private_dir();
    let store = Store::open(dir.path()).unwrap();
    store
        .conn
        .execute_batch(
            "DROP INDEX op_journal_unsettled_starts;
         PRAGMA user_version = 25;
         WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<10000)
         INSERT INTO op_journal(kid,jti,payload_sha256,state,session_id,admitted_at,cap)
         SELECT 'test', CAST(x AS TEXT), X'00', 'done', 'history', 0, 'session.start' FROM n;",
        )
        .unwrap();
    for (id, cap, state) in [
        ("admitted", "session.start", "admitted"),
        ("dispatching", "session.start", "dispatching"),
        ("uncertain", "session.start", "uncertain"),
        ("failed", "session.start", "failed"),
        ("other", "session.write", "admitted"),
    ] {
        store
            .conn
            .execute(
                "INSERT INTO op_journal(kid,jti,payload_sha256,state,session_id,admitted_at,cap)
             VALUES('test',?1,X'00',?2,?1,0,?3)",
                rusqlite::params![id, state, cap],
            )
            .unwrap();
    }
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    for id in ["admitted", "dispatching", "uncertain"] {
        assert!(store.session_unsettled(id).unwrap());
    }
    for id in ["history", "failed", "other", "missing"] {
        assert!(!store.session_unsettled(id).unwrap());
    }
    let plan: String = store
        .conn
        .query_row(
            "EXPLAIN QUERY PLAN SELECT COUNT(*) FROM op_journal WHERE session_id = ?1
         AND cap = 'session.start' AND state NOT IN ('done', 'failed')",
            ["missing"],
            |r| r.get(3),
        )
        .unwrap();
    assert!(
        plan.contains("SEARCH op_journal USING INDEX op_journal_unsettled_starts"),
        "{plan}"
    );
    store
        .conn
        .execute(
            "UPDATE op_journal SET state='done' WHERE jti='uncertain'",
            [],
        )
        .unwrap();
    assert!(!store.session_unsettled("uncertain").unwrap());
    drop(store);
    assert!(!Store::open(dir.path())
        .unwrap()
        .session_unsettled("uncertain")
        .unwrap());
}

// ---- private channel: offers, challenges and private reads ----

fn offer_for(signer: &Signer, challenge: &str, dlg: Option<&str>) -> super::envelope::PeerOffer {
    super::envelope::PeerOffer {
        kid: signer.kid.clone(),
        dlg: dlg.map(str::to_owned),
        payload_sha256: vec![7; 32],
        challenge: challenge.into(),
        sdp_sha256: "A".repeat(43),
        fingerprint: format!("sha-256 {}", ["AB"; 32].join(":")),
    }
}

#[test]
fn a_peer_challenge_is_used_once_expires_and_does_not_survive_a_host_restart() {
    let dir = private_dir();
    let signer = Signer::new();
    enroll(dir.path(), "owner", &signer, &["session.start"]).unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let now = store::now_secs();

    let (first, exp) = store.issue_peer_challenge(now).unwrap().unwrap();
    assert_eq!(exp, now + store::PEER_CHALLENGE_TTL_SECS);
    assert_eq!(
        store
            .admit_peer_offer(&offer_for(&signer, &first, None), now)
            .unwrap(),
        None
    );
    assert!(
        store
            .admit_peer_offer(&offer_for(&signer, &first, None), now)
            .unwrap()
            .is_some(),
        "reused"
    );

    let (late, exp) = store.issue_peer_challenge(now).unwrap().unwrap();
    assert!(
        store
            .admit_peer_offer(&offer_for(&signer, &late, None), exp + 1)
            .unwrap()
            .is_some(),
        "expired"
    );
    assert!(
        store
            .admit_peer_offer(&offer_for(&signer, &"0".repeat(32), None), now)
            .unwrap()
            .is_some(),
        "unknown"
    );

    let (before_restart, _) = store.issue_peer_challenge(now).unwrap().unwrap();
    drop(store);
    let mut store = Store::open(dir.path()).unwrap();
    store.expire_peer_challenges(now).unwrap();
    assert!(
        store
            .admit_peer_offer(&offer_for(&signer, &before_restart, None), now)
            .unwrap()
            .is_some(),
        "survived a restart"
    );
}

#[test]
fn open_peer_challenges_are_bounded() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let now = store::now_secs();
    for _ in 0..16 {
        assert!(store.issue_peer_challenge(now).unwrap().is_some());
    }
    assert!(store.issue_peer_challenge(now).unwrap().is_none());
    // Expired ones no longer count.
    assert!(store.issue_peer_challenge(now + 61).unwrap().is_some());
}

/// A delegated offer needs a live, unrevoked delegation for this key whose parent
/// is an unrevoked passkey. The challenge is spent even when the answer is no.
#[test]
fn a_delegated_offer_needs_a_live_delegation_from_an_unrevoked_passkey() {
    let dir = private_dir();
    let browser = Signer::new();
    let parent = Signer::new();
    enroll(dir.path(), "owner", &parent, &["session.start"]).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
    db.execute(
        "UPDATE credentials SET auth = 'passkey' WHERE cred_id = ?1",
        [&parent.kid],
    )
    .unwrap();
    let now = store::now_secs();
    let dlg = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    db.execute(
        "INSERT INTO delegations(dlg_id, parent_cred, browser_kid, browser_pub, alg, caps, issued_at, not_after)
         VALUES(?1, ?2, ?3, x'00', 'es256', 'history.read', ?4, ?5)",
        rusqlite::params![dlg, parent.kid, browser.kid, now, now + 100],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let mut attempt = |at: i64| {
        let (challenge, _) = store.issue_peer_challenge(at).unwrap().unwrap();
        let first = store
            .admit_peer_offer(&offer_for(&browser, &challenge, Some(dlg)), at)
            .unwrap();
        let again = store
            .admit_peer_offer(&offer_for(&browser, &challenge, Some(dlg)), at)
            .unwrap();
        assert!(
            again.is_some(),
            "a refused offer must still spend its challenge"
        );
        first
    };
    assert_eq!(attempt(now), None);
    assert!(attempt(now + 101).is_some(), "expired delegation");
    db.execute(
        "UPDATE credentials SET revoked_at = 1 WHERE cred_id = ?1",
        [&parent.kid],
    )
    .unwrap();
    assert!(attempt(now).is_some(), "revoked parent");
    db.execute(
        "UPDATE credentials SET revoked_at = NULL, auth = 'raw_key' WHERE cred_id = ?1",
        [&parent.kid],
    )
    .unwrap();
    assert!(attempt(now).is_some(), "raw-key parent");
    db.execute(
        "UPDATE credentials SET auth = 'passkey' WHERE cred_id = ?1",
        [&parent.kid],
    )
    .unwrap();
    db.execute(
        "UPDATE delegations SET revoked_at = 1 WHERE dlg_id = ?1",
        [dlg],
    )
    .unwrap();
    assert!(attempt(now).is_some(), "revoked delegation");
}

#[test]
fn a_peer_offer_is_verified_strictly_and_is_never_an_operation() {
    let dir = private_dir();
    let signer = Signer::new();
    enroll(dir.path(), "owner", &signer, &["session.start"]).unwrap();
    let host = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let fp = format!("sha-256 {}", ["AB"; 32].join(":"));
    let args = |extra: &str| {
        format!(
            r#"{{"challenge":"{JTI}","sdp_sha256":"{}","fingerprint":"{fp}"{extra}}}"#,
            "A".repeat(43)
        )
    };
    let verify = |op: &str, sess: &str, args: &str| {
        let frame = signer.sign_bytes(
            signer
                .op_payload(&host, op, sess, args, JTI, now, now + 60)
                .as_bytes(),
        );
        super::envelope::verify_peer_offer(&frame, Alg::Ed25519, &signer.public, &host, now, None)
    };
    let offer = verify("peer.offer", "host", &args("")).unwrap();
    assert_eq!(
        (offer.challenge.as_str(), offer.fingerprint.as_str()),
        (JTI, fp.as_str())
    );
    assert!(
        verify("peer.offer", SESSION, &args("")).is_err(),
        "session scoped"
    );
    assert!(
        verify("peer.offer", "host", &args(r#","x":1"#)).is_err(),
        "unknown field"
    );
    assert!(
        verify("peer.offer", "host", &args("").replace("AB:", "ab:")).is_err(),
        "fingerprint"
    );
    assert!(
        verify("session.end", "host", &args("")).is_err(),
        "another operation"
    );
    // And the operation verifier never accepts an offer.
    let frame = signer.sign_bytes(
        signer
            .op_payload(&host, "peer.offer", "host", &args(""), JTI, now, now + 60)
            .as_bytes(),
    );
    assert_eq!(
        super::envelope::verify(&frame, Alg::Ed25519, &signer.public, &host, now),
        Err(super::envelope::Reject::UnknownOperation)
    );
}

#[test]
fn private_reads_need_the_history_grant_for_that_session_and_strict_bounds() {
    let dir = private_dir();
    let reader = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &reader,
        &[&format!("history.read:{SESSION}")],
    )
    .unwrap();
    let writer = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &writer,
        &[&format!("session.write:{SESSION}")],
    )
    .unwrap();
    Store::open(dir.path())
        .unwrap()
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: "/w".into(),
                resume_id: None,
                launcher: Default::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    let host = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let mut n = 0u32;
    let mut decide_as = |signer: &Signer, op: &str, args: &str| {
        n += 1;
        let jti = format!("{n:032x}");
        let payload = signer.op_payload(&host, op, SESSION, args, &jti, now, now + 60);
        decide(dir.path(), &signer.sign_bytes(payload.as_bytes()), now).unwrap()
    };
    let get = format!(r#"{{"session":"{SESSION}","after":0,"limit":32}}"#);
    let search = format!(r#"{{"session":"{SESSION}","query":"vault","limit":20}}"#);
    assert!(matches!(
        decide_as(&reader, "history.get", &get),
        Decision::Execute(_)
    ));
    assert!(matches!(
        decide_as(&reader, "history.search", &search),
        Decision::Execute(_)
    ));
    assert!(matches!(
        decide_as(&writer, "history.get", &get),
        Decision::Refused(_)
    ));
    for bad in [
        format!(r#"{{"session":"{SESSION}","after":0,"limit":33}}"#),
        format!(r#"{{"session":"{SESSION}","after":0,"limit":0}}"#),
        format!(r#"{{"session":"{SESSION}","after":9223372036854775808,"limit":1}}"#),
        format!(r#"{{"session":"{SESSION}","after":-1,"limit":1}}"#),
        format!(r#"{{"session":"{SESSION}","after":0}}"#),
    ] {
        assert!(
            matches!(
                decide_as(&reader, "history.get", &bad),
                Decision::Refused(_)
            ),
            "{bad}"
        );
    }
    for bad in [
        format!(
            r#"{{"session":"{SESSION}","query":"{}","limit":1}}"#,
            "q".repeat(257)
        ),
        format!(r#"{{"session":"{SESSION}","query":"  ","limit":1}}"#),
        format!(r#"{{"session":"{SESSION}","query":"x","limit":21}}"#),
    ] {
        assert!(
            matches!(
                decide_as(&reader, "history.search", &bad),
                Decision::Refused(_)
            ),
            "{bad}"
        );
    }
}

#[test]
fn a_native_session_maps_to_one_canonical_id_and_its_binding_wins() {
    use crate::commands::local_host::history::{History, Source};
    use conversations_core::{AgentKind, AgentLauncher};
    let dir = private_dir();
    ensure_dir(dir.path()).unwrap();
    let native = "ses_2f9a6c1d8e7b";

    // Not a session id and nothing recorded: the derived id, stable, a valid
    // session id, and specific to the agent.
    let derived = canonical_for_native(dir.path(), AgentKind::OpenCode, native).unwrap();
    assert_eq!(derived, derived_session_id(AgentKind::OpenCode, native));
    assert_eq!(
        canonical_for_native(dir.path(), AgentKind::OpenCode, native).unwrap(),
        derived
    );
    assert!(envelope::valid_session_id(&derived));
    assert_ne!(derived, derived_session_id(AgentKind::Claude, native));
    // A native id that is a session id stays itself.
    assert_eq!(
        canonical_for_native(dir.path(), AgentKind::Claude, SESSION).unwrap(),
        SESSION
    );

    // History already stored under a session: that session.
    let stored = "7c2e9f1a-3b4d-4e5f-8a6b-1c2d3e4f5a6b";
    let message = conversations_core::parse_line(&serde_json::json!({
        "type": "user", "uuid": "m1", "sessionId": native,
        "timestamp": "2026-11-02T10:00:00.000Z",
        "message": {"role": "user", "content": "x"}
    }))
    .unwrap();
    History::open(dir.path())
        .unwrap()
        .ingest(
            stored,
            &Source {
                agent: AgentKind::OpenCode,
                native_id: native.into(),
                origin: "db".into(),
            },
            &[message],
        )
        .unwrap();
    assert_eq!(
        canonical_for_native(dir.path(), AgentKind::OpenCode, native).unwrap(),
        stored
    );

    // A canonical record bound to the native session wins over both.
    let bound = "1a2b3c4d-5e6f-4a1b-9c2d-3e4f5a6b7c8d";
    Store::open(dir.path())
        .unwrap()
        .insert_session(
            &sessions::LocalSession {
                session_id: bound.into(),
                agent: AgentKind::OpenCode,
                cwd: "/work".into(),
                resume_id: Some(native.into()),
                launcher: AgentLauncher::default(),
                adk_statusline: false,
            },
            "adopted",
        )
        .unwrap();
    assert_eq!(
        canonical_for_native(dir.path(), AgentKind::OpenCode, native).unwrap(),
        bound
    );
}

/// An explicitly selected OpenCode session gets a canonical record the signed
/// read path can address: listed, read and searched under its canonical id by
/// a key granted read access, the same record every time, and a conflicting
/// record is refused rather than retargeted.
#[test]
fn an_adopted_native_session_is_listed_read_and_searched_through_signed_grants() {
    use crate::commands::local_host::history::{History, Source};
    use conversations_core::AgentKind;
    let dir = private_dir();
    let native = "ses_5b1e0c7a9d2f";
    let reader = Signer::new();
    enroll(dir.path(), "owner", &reader, &["history.read"]).unwrap();
    let host = host_id(dir.path()).unwrap();
    let now = store::now_secs();
    let mut n = 0u32;
    let mut admit = |op: &str, sess: &str, args: &str| {
        n += 1;
        let payload = reader.op_payload(&host, op, sess, args, &format!("{n:032x}"), now, now + 60);
        match decide(dir.path(), &reader.sign_bytes(payload.as_bytes()), now).unwrap() {
            Decision::Execute(op) => op,
            _ => panic!("{op} was not admitted"),
        }
    };
    let listed = |op: &super::envelope::Verified| {
        Store::open(dir.path())
            .unwrap()
            .readable_sessions(op, None, 50, now, None)
            .unwrap()
            .0
            .into_iter()
            .map(|s| (s.session_id, s.agent, s.cwd))
            .collect::<Vec<_>>()
    };
    let list_args = r#"{"after":null,"limit":50}"#;
    let before = admit("sessions.list", "host", list_args);
    assert!(listed(&before).is_empty());

    let id = adopt_native(
        dir.path(),
        AgentKind::OpenCode,
        native,
        Some("/work/opencode"),
    )
    .unwrap();
    assert_eq!(id, derived_session_id(AgentKind::OpenCode, native));
    assert_eq!(
        adopt_native(dir.path(), AgentKind::OpenCode, native, Some("/elsewhere")).unwrap(),
        id,
        "repeated discovery reuses the record"
    );
    let record = lookup(dir.path(), &id).unwrap().unwrap();
    assert_eq!(record.agent, AgentKind::OpenCode);
    assert_eq!(record.cwd, "/work/opencode");
    assert_eq!(record.resume_id.as_deref(), Some(native));
    assert!(adopt_native(dir.path(), AgentKind::OpenCode, "ses_other", None).is_err());

    let message = conversations_core::parse_line(&serde_json::json!({
        "type": "user", "uuid": "m1", "sessionId": native,
        "timestamp": "2026-11-02T10:00:00.000Z",
        "message": {"role": "user", "content": "opencode vault marker"}
    }))
    .unwrap();
    History::open(dir.path())
        .unwrap()
        .ingest(
            &id,
            &Source {
                agent: AgentKind::OpenCode,
                native_id: native.into(),
                origin: "/home/opencode.db".into(),
            },
            &[message],
        )
        .unwrap();

    let after = admit("sessions.list", "host", list_args);
    assert_eq!(
        listed(&after),
        vec![(
            id.clone(),
            "opencode".to_owned(),
            "/work/opencode".to_owned()
        )]
    );
    admit(
        "history.get",
        &id,
        &format!(r#"{{"session":"{id}","after":0,"limit":32}}"#),
    );
    let (items, _) = History::open(dir.path())
        .unwrap()
        .page(&id, 0, 32, 1 << 20, false)
        .unwrap();
    assert!(serde_json::to_string(&items)
        .unwrap()
        .contains("opencode vault marker"));
    admit(
        "history.search",
        &id,
        &format!(r#"{{"session":"{id}","query":"vault","limit":20}}"#),
    );
    assert_eq!(
        History::open(dir.path())
            .unwrap()
            .search("vault", Some(&id), 20)
            .unwrap()
            .len(),
        1
    );

    // A record with the canonical id bound elsewhere is refused, not retargeted.
    let claude = "9e8d7c6b-5a4f-4e3d-8c2b-1a0f9e8d7c6b";
    Store::open(dir.path())
        .unwrap()
        .insert_session(
            &sessions::LocalSession {
                session_id: claude.into(),
                agent: AgentKind::Claude,
                cwd: "/w".into(),
                resume_id: Some("another-native".into()),
                launcher: Default::default(),
                adk_statusline: false,
            },
            "adopted",
        )
        .unwrap();
    assert!(adopt_native(dir.path(), AgentKind::Claude, claude, Some("/w")).is_err());
    assert_eq!(
        lookup(dir.path(), claude)
            .unwrap()
            .unwrap()
            .resume_id
            .as_deref(),
        Some("another-native")
    );
}

/// Build and sign a `pr.sync` frame under a delegation whose stored caps the
/// caller names exactly. The caller provides the parent passkey credential's
/// kid, the delegation id, the browser signing key and its public bytes; the
/// signed envelope mirrors the real browser's shape (`sess` = signed session,
/// `aud` = host id). Used by the PR-refresh regression tests below so each one
/// exercises the exact end-to-end verify + admit path.
#[allow(clippy::too_many_arguments)]
fn sign_delegated_pr_sync(
    host: &str,
    session: &str,
    browser_kid: &str,
    browser_pair: &ring::signature::EcdsaKeyPair,
    rng: &ring::rand::SystemRandom,
    dlg: &str,
    jti: &str,
    now: i64,
) -> super::envelope::SignedFrame {
    let args = format!(r#"{{"session":"{session}","owner":"octo","repo":"repo","number":7}}"#);
    let payload = format!(
        r#"{{"v":1,"typ":"op","aud":"{host}","kid":"{browser_kid}","dlg":"{dlg}","op":"pr.sync","sess":"{session}","jti":"{jti}","iat":{now},"exp":{},"args":{args}}}"#,
        now + 60
    );
    let mut message = super::envelope::DOMAIN_OP.to_vec();
    message.extend_from_slice(payload.as_bytes());
    super::envelope::SignedFrame {
        payload: payload.as_bytes().to_vec(),
        sig: browser_pair.sign(rng, &message).unwrap().as_ref().to_vec(),
        kid: browser_kid.to_owned(),
    }
}

/// The legacy four-cap owner credential observed on this laptop (see
/// `LIVE-EVIDENCE.json`) was approved with only
/// `history.read,session.reopen,session.start,session.write`. Under the current
/// rule — PR refresh follows `session.write` on the exact signed session — the
/// hosted dashboard's `pr.sync` is admitted directly: the four-cap set already
/// contains `session.write`, no local upgrade, re-enrollment or extra Touch ID
/// is needed. A standalone `session.pr_sync` grant is no longer independently
/// sufficient: a credential that holds only the obsolete cap is refused. The
/// obsolete cap stays parseable so existing ceilings and grant rows are not
/// corrupted — they just do not authorize anything on their own.
#[test]
fn legacy_four_cap_owner_admits_pr_sync_without_pr_sync_cap() {
    let dir = private_dir();
    let parent = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &parent,
        &[
            "history.read",
            "session.reopen",
            "session.start",
            "session.write",
        ],
    )
    .unwrap();
    // Passkey-derived delegations only parent off a `passkey` credential. The
    // store's admission, grant and ceiling rules are independent of the auth
    // method that originally approved the owner key.
    let db = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
    db.execute(
        "UPDATE credentials SET auth = 'passkey' WHERE cred_id = ?1",
        [&parent.kid],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: dir.path().to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    drop(store);
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let browser_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let browser_public = browser_pair.public_key().as_ref().to_vec();
    let browser_kid = super::envelope::key_id(&browser_public);
    let now = store::now_secs();
    let host = host_id(dir.path()).unwrap();
    // The live-evidence delegation: four caps, no `session.pr_sync`, no extra
    // Touch ID. `session.write` is exactly what `pr.sync` now needs.
    let dlg = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    db.execute(
        "INSERT INTO delegations(dlg_id, parent_cred, browser_kid, browser_pub, alg, caps, issued_at, not_after)
         VALUES(?1, ?2, ?3, ?4, 'es256', ?5, ?6, ?7)",
        rusqlite::params![
            dlg,
            parent.kid,
            browser_kid,
            browser_public,
            "history.read,session.reopen,session.start,session.write",
            now,
            now + 3600,
        ],
    )
    .unwrap();
    let frame = sign_delegated_pr_sync(
        &host,
        SESSION,
        &browser_kid,
        &browser_pair,
        &rng,
        dlg,
        "11111111111111111111111111111111",
        now,
    );
    let decision = decide(dir.path(), &frame, now).unwrap();
    assert!(
        matches!(decision, Decision::Execute(_)),
        "a legacy four-cap owner delegation must drive PR refresh with no upgrade: {decision:?}"
    );
    // The authority carried by the admitted op is session.write, not the
    // obsolete pr_sync — so the target recorded later by the dispatch layer
    // will poll under write (which this delegation holds).
    if let Decision::Execute(verified) = decision {
        assert_eq!(verified.op.capability(), Cap::SessionWrite);
    }
}

/// A credential that only holds the obsolete `session.pr_sync` grant — and no
/// `session.write` — cannot drive PR refresh any more: standalone legacy
/// pr_sync is not an independently sufficient authority. The cap string still
/// parses (otherwise opening a database that stores it would fail), but
/// `pr.sync` enforces `session.write`.
#[test]
fn standalone_legacy_pr_sync_credential_no_longer_authorizes_pr_sync() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &owner,
        &[&format!("session.pr_sync:{SESSION}")],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: dir.path().to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    drop(store);
    let now = store::now_secs();
    let host = host_id(dir.path()).unwrap();
    let args = format!(r#"{{"session":"{SESSION}","owner":"octo","repo":"repo","number":7}}"#);
    let payload = owner.op_payload(&host, "pr.sync", SESSION, &args, JTI, now, now + 60);
    let frame = owner.sign_bytes(payload.as_bytes());
    assert!(
        matches!(
            decide(dir.path(), &frame, now).unwrap(),
            Decision::Refused(_)
        ),
        "a credential without session.write must not drive PR refresh via the obsolete cap"
    );
}

/// `session.write` for session A is not `session.write` for session B. A
/// signer may refresh only pull requests of the exact signed session.
#[test]
fn pr_sync_is_scoped_to_the_signed_session_so_write_on_a_is_not_write_on_b() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &owner,
        &[&format!("session.write:{SESSION}"), "session.start"],
    )
    .unwrap();
    let other = "5e1aeb93-5aba-419e-8856-a7c721406279";
    let mut store = Store::open(dir.path()).unwrap();
    for id in [SESSION, other] {
        store
            .insert_session(
                &sessions::LocalSession {
                    session_id: id.into(),
                    agent: conversations_core::AgentKind::Claude,
                    cwd: dir.path().to_string_lossy().into_owned(),
                    resume_id: None,
                    launcher: conversations_core::AgentLauncher::default(),
                    adk_statusline: false,
                },
                "signed_start",
            )
            .unwrap();
    }
    drop(store);
    let now = store::now_secs();
    let host = host_id(dir.path()).unwrap();
    // Admitted for the exact session this key may write to.
    let args_a = format!(r#"{{"session":"{SESSION}","owner":"octo","repo":"repo","number":7}}"#);
    let same = owner.sign_bytes(
        owner
            .op_payload(&host, "pr.sync", SESSION, &args_a, JTI, now, now + 60)
            .as_bytes(),
    );
    assert!(matches!(
        decide(dir.path(), &same, now).unwrap(),
        Decision::Execute(_)
    ));
    // Cross-session: the signed session changes to one the signer does not
    // hold write on, and admission refuses it. A fresh jti avoids replay.
    let args_b = format!(r#"{{"session":"{other}","owner":"octo","repo":"repo","number":7}}"#);
    let cross = owner.sign_bytes(
        owner
            .op_payload(
                &host,
                "pr.sync",
                other,
                &args_b,
                "22222222222222222222222222222222",
                now,
                now + 60,
            )
            .as_bytes(),
    );
    assert!(
        matches!(
            decide(dir.path(), &cross, now).unwrap(),
            Decision::Refused(_)
        ),
        "a writer on session A must not be able to refresh pull requests of session B"
    );
}

/// A read-only credential (only `history.read`) cannot refresh pull requests:
/// write access is the boundary that gates both terminal input and PR refresh.
#[test]
fn pr_sync_refuses_history_read_only_credential() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &owner,
        &["history.read", "session.start"],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: dir.path().to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    drop(store);
    let now = store::now_secs();
    let host = host_id(dir.path()).unwrap();
    let args = format!(r#"{{"session":"{SESSION}","owner":"octo","repo":"repo","number":7}}"#);
    let frame = owner.sign_bytes(
        owner
            .op_payload(&host, "pr.sync", SESSION, &args, JTI, now, now + 60)
            .as_bytes(),
    );
    assert!(
        matches!(
            decide(dir.path(), &frame, now).unwrap(),
            Decision::Refused(_)
        ),
        "a read-only viewer must not be able to drive PR refresh"
    );
}

/// On initialization, remembered PR targets whose recording authority was the
/// obsolete `session.pr_sync` cap are migrated to `session.write`, so the
/// background poll re-authorizes them against the recording credential's
/// CURRENT `session.write` grant. A credential that no longer has
/// `session.write` loses the target; a credential that still has it keeps it.
#[test]
fn migration_rewrites_recorded_pr_target_cap_from_legacy_pr_sync() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &owner,
        &[
            "history.read",
            "session.reopen",
            "session.start",
            "session.write",
        ],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: dir.path().to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    drop(store);
    // Legacy pr_sync and write grants have distinct activation epochs.
    let now = store::now_secs();
    let conn = rusqlite::Connection::open(dir.path().join("authz.db")).unwrap();
    conn.execute(
        "INSERT INTO grants(cred_id,session_id,cap,granted_at) VALUES(?1,'*','session.pr_sync',?2)",
        rusqlite::params![owner.kid, now],
    )
    .unwrap();
    let epoch: i64 = conn
        .query_row(
            "SELECT epoch FROM grants WHERE cred_id=?1 AND cap='session.pr_sync'",
            [&owner.kid],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute(
        "INSERT INTO session_pr_targets(session_id, owner, repo, number, added_at, kid, dlg, cap, epoch)
         VALUES(?1, 'octo', 'repo', 7, ?2, ?3, NULL, 'session.pr_sync', ?4)",
        rusqlite::params![SESSION, now, owner.kid, epoch],
    )
    .unwrap();
    conn.execute(
        "UPDATE credentials SET auth='passkey' WHERE cred_id=?1",
        [&owner.kid],
    )
    .unwrap();
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    let rng = ring::rand::SystemRandom::new();
    for (number, caps, expires, revoked) in [
        (8, "session.write", now + 3600, None),
        (9, "session.write", now + 3600, Some(now)),
        (10, "session.write", now - 1, None),
        (11, "history.read", now + 3600, None),
    ] {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = pair.public_key().as_ref();
        let kid = super::envelope::key_id(public);
        let dlg = format!("migration-{number}");
        conn.execute(
            "INSERT INTO delegations(dlg_id,parent_cred,browser_kid,browser_pub,alg,caps,issued_at,not_after,revoked_at)
             VALUES(?1,?2,?3,?4,'es256',?5,?6,?7,?8)",
            rusqlite::params![dlg,owner.kid,kid,public,caps,now,expires,revoked],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_pr_targets(session_id,owner,repo,number,added_at,kid,dlg,cap,epoch)
             VALUES(?1,'octo','repo',?2,?3,?4,?5,'session.pr_sync',?6)",
            rusqlite::params![SESSION,number,now,kid,dlg,epoch],
        ).unwrap();
    }
    conn.pragma_update(None, "user_version", 12).unwrap();
    drop(conn);
    // Re-open: the migration runs.
    let store = Store::open(dir.path()).unwrap();
    let migrated: String = store
        .connection()
        .query_row(
            "SELECT cap FROM session_pr_targets WHERE session_id = ?1 AND number=7",
            [SESSION],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(migrated, Cap::SessionWrite.as_str());
    // Polling re-authorizes under the recording credential's CURRENT grants:
    // the owner still has `session.write`, so the target is returned.
    let targets = store.pr_targets(SESSION, now).unwrap();
    assert_eq!(
        targets,
        vec![
            ("octo".to_owned(), "repo".to_owned(), 7i64),
            ("octo".to_owned(), "repo".to_owned(), 8i64),
        ],
        "only the direct and live write delegation survive migration"
    );
    store
        .connection()
        .execute(
            "UPDATE grants SET revoked_at=?1 WHERE cap='session.write'",
            [now],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE grants SET revoked_at=NULL WHERE cap='session.write'",
            [],
        )
        .unwrap();
    assert!(
        store.pr_targets(SESSION, now).unwrap().is_empty(),
        "migration binds the current write activation, never a later re-grant"
    );
}

/// Per-target gradual backoff: a target whose metadata is unchanged doubles
/// its delay every successful poll, up to the ceiling; a change resets it to
/// the floor; a transient failure doubles the delay without clobbering the
/// last-seen fingerprint so the NEXT good read can still detect
/// "changed-since-last-success". Each target's schedule is independent of
/// its neighbours.
#[test]
fn pr_poll_backoff_grows_until_a_change_and_isolates_per_target() {
    use super::store::{PR_POLL_MAX_DELAY_SECS, PR_POLL_MIN_DELAY_SECS};
    let dir = private_dir();
    let owner = Signer::new();
    enroll(
        dir.path(),
        "owner",
        &owner,
        &[&format!("session.write:{SESSION}"), "session.start"],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: dir.path().to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
    let now = store::now_secs();
    let authority_template = super::cutover::Authority {
        kid: owner.kid.clone(),
        dlg: None,
        session: SESSION.into(),
        cap: Cap::SessionWrite.as_str().into(),
        epoch: None,
        membership_epoch: None,
        exp: None,
    };
    let authority = super::cutover::Authority {
        epoch: store.current_epoch(&authority_template, now).unwrap(),
        ..authority_template
    };

    // Reads a target's on-disk (next_poll_at - now, current_delay_secs, fingerprint)
    // so the test can assert each target's state independently.
    let state = |store: &Store, number: i64, at: i64| -> (i64, i64, Option<String>) {
        store
            .connection()
            .query_row(
                "SELECT next_poll_at, current_delay_secs, fingerprint
                 FROM session_pr_targets
                 WHERE session_id = ?1 AND owner = ?2 AND repo = ?3 AND number = ?4",
                rusqlite::params![SESSION, "octo", "repo", number],
                |r| Ok((r.get::<_, i64>(0)? - at, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    };

    let live = std::collections::HashSet::new();
    store
        .record_pr_target(SESSION, "octo", "repo", 7, Some(&authority), &live, now)
        .unwrap();
    store
        .record_pr_target(SESSION, "octo", "repo", 8, Some(&authority), &live, now)
        .unwrap();

    // Both targets are due immediately on first record.
    let due: Vec<_> = store
        .pr_targets_poll_candidates(SESSION, now, false)
        .unwrap()
        .into_iter()
        .map(|(o, r, n, _)| (o, r, n))
        .collect();
    assert_eq!(
        due,
        vec![
            ("octo".into(), "repo".into(), 7i64),
            ("octo".into(), "repo".into(), 8i64),
        ],
    );

    // Unchanged poll of #7 doubles its delay; #8 is not touched.
    store
        .apply_pr_poll_outcome(SESSION, "octo", "repo", 7, Some("fp-a"), false, now)
        .unwrap();
    let (delta_7, delay_7, _) = state(&store, 7, now);
    assert_eq!(
        (delta_7, delay_7),
        (PR_POLL_MIN_DELAY_SECS * 2, PR_POLL_MIN_DELAY_SECS * 2),
        "first unchanged outcome must double the floor",
    );
    let due_at_t0: Vec<_> = store
        .pr_targets_poll_candidates(SESSION, now, false)
        .unwrap()
        .into_iter()
        .map(|(_, _, n, _)| n)
        .collect();
    assert_eq!(
        due_at_t0,
        vec![8i64],
        "#8 must stay independently due while #7 backs off",
    );

    // Walk the schedule forward until it reaches the ceiling. Advancing wall
    // time in sync with the growing delay simulates the daemon waking at each
    // target's own schedule, not on every neighbour's tick.
    let mut t = now + PR_POLL_MIN_DELAY_SECS * 2;
    let mut expected_delay = PR_POLL_MIN_DELAY_SECS * 2;
    while expected_delay < PR_POLL_MAX_DELAY_SECS {
        store
            .apply_pr_poll_outcome(SESSION, "octo", "repo", 7, Some("fp-a"), false, t)
            .unwrap();
        expected_delay = (expected_delay * 2).min(PR_POLL_MAX_DELAY_SECS);
        let (_, delay, fp) = state(&store, 7, t);
        assert_eq!(delay, expected_delay);
        assert_eq!(fp.as_deref(), Some("fp-a"));
        t += expected_delay;
    }
    assert_eq!(
        expected_delay, PR_POLL_MAX_DELAY_SECS,
        "repeated unchanged outcomes must cap at the ceiling",
    );
    // Further unchanged outcomes stay AT the ceiling.
    store
        .apply_pr_poll_outcome(SESSION, "octo", "repo", 7, Some("fp-a"), false, t)
        .unwrap();
    assert_eq!(state(&store, 7, t).1, PR_POLL_MAX_DELAY_SECS);

    // A changed poll of #7 resets its delay back to the floor.
    store
        .apply_pr_poll_outcome(SESSION, "octo", "repo", 7, Some("fp-b"), true, t)
        .unwrap();
    let (_, delay, fp) = state(&store, 7, t);
    assert_eq!(
        (delay, fp.as_deref()),
        (PR_POLL_MIN_DELAY_SECS, Some("fp-b")),
        "a change must reset to the floor and record the new fingerprint",
    );

    // Transient failure: pass None fingerprint. The delay doubles but the
    // last-seen fingerprint is preserved so a later good read still sees the
    // change against "fp-b".
    store
        .apply_pr_poll_outcome(SESSION, "octo", "repo", 7, None, false, t)
        .unwrap();
    let (_, delay, fp) = state(&store, 7, t);
    assert_eq!(
        (delay, fp.as_deref()),
        (PR_POLL_MIN_DELAY_SECS * 2, Some("fp-b")),
        "transient failure must double without clobbering the last good fingerprint",
    );

    // A new signed pr.sync (record_pr_target with the same key) is the
    // "manual bypass" lane: it resets the target's schedule and clears the
    // last-seen fingerprint so the next poll fires immediately at the floor.
    let later = t + 10;
    store
        .record_pr_target(SESSION, "octo", "repo", 7, Some(&authority), &live, later)
        .unwrap();
    let (delta, delay, fp) = state(&store, 7, later);
    assert_eq!(
        (delay, fp),
        (PR_POLL_MIN_DELAY_SECS, None),
        "manual bypass must reset to the floor and clear the fingerprint",
    );
    assert!(
        delta <= 0,
        "manual bypass must make the target due immediately (delta={delta})",
    );

    // A target first recorded AFTER another target is deep in backoff does
    // NOT inherit that neighbour's stale delay: new targets start at the
    // floor regardless of their siblings' state.
    store
        .apply_pr_poll_outcome(SESSION, "octo", "repo", 8, Some("fp-8"), false, later)
        .unwrap();
    store
        .apply_pr_poll_outcome(SESSION, "octo", "repo", 8, Some("fp-8"), false, later)
        .unwrap();
    store
        .record_pr_target(SESSION, "octo", "repo", 9, Some(&authority), &live, later)
        .unwrap();
    let (delta_9, delay_9, fp_9) = state(&store, 9, later);
    assert_eq!(
        (delay_9, fp_9),
        (PR_POLL_MIN_DELAY_SECS, None),
        "a new target starts at the floor, not inheriting siblings' delay",
    );
    assert!(
        delta_9 <= 0,
        "a new target must be due immediately on first record",
    );
}

/// Owner-only caps must never land on an agent credential through the local
/// upgrade path, even when a caller passes a known agent key id.
#[test]
fn grant_owner_only_caps_refuses_agent_credentials_and_revoked_keys() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    let agent = Signer::new();
    enroll(
        dir.path(),
        "agent",
        &agent,
        &[&format!("session.write:{SESSION}")],
    )
    .unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let agent_refusal = store
        .grant_owner_only_caps(&agent.kid, &[Cap::PrSync])
        .unwrap_err()
        .to_string();
    assert!(
        agent_refusal.contains("owner credential"),
        "{agent_refusal}"
    );
    store
        .connection()
        .execute(
            "UPDATE credentials SET revoked_at = 1 WHERE cred_id = ?1",
            [&owner.kid],
        )
        .unwrap();
    let revoked = store
        .grant_owner_only_caps(&owner.kid, &[Cap::PrSync])
        .unwrap_err()
        .to_string();
    assert!(revoked.contains("revoked"), "{revoked}");
}

#[test]
fn uncertain_imported_continuation_cannot_fork_with_a_new_operation() {
    let dir = private_dir();
    let owner = Signer::new();
    let host = enroll(dir.path(), "owner", &owner, &["session.reopen"]).unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .insert_imported_session(
            &sessions::LocalSession {
                session_id: SESSION.into(),
                agent: conversations_core::AgentKind::Codex,
                cwd: dir.path().to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "continuation",
        )
        .unwrap();
    let now = store::now_secs();
    let first = owner.sign_bytes(
        owner
            .reopen_payload(&host, SESSION, JTI, now, now + 60)
            .as_bytes(),
    );
    let Decision::Execute(op) = decide(dir.path(), &first, now).unwrap() else {
        panic!("first continuation must run")
    };
    begin(dir.path(), &op).unwrap();
    recover(dir.path()).unwrap();
    assert!(
        matches!(decide(dir.path(), &first, now).unwrap(), Decision::Replay { state, .. } if state == "uncertain")
    );
    let second = owner.sign_bytes(
        owner
            .reopen_payload(
                &host,
                SESSION,
                "ffffffffffffffffffffffffffffffff",
                now,
                now + 60,
            )
            .as_bytes(),
    );
    assert!(
        matches!(decide(dir.path(), &second, now).unwrap(), Decision::Refused(reason) if reason.contains("continuation"))
    );
    // Once a native identity is established, ordinary reopen is safe: it resumes
    // that identity rather than creating another fresh session.
    store.bind_resume_once(SESSION, "native-confirmed").unwrap();
    assert!(matches!(
        decide(dir.path(), &second, now).unwrap(),
        Decision::Execute(_)
    ));
}

/// Permanent refusal survives a store reopen, is keyed by the identity key, and
/// is cleared by `pair_machine` so the pair command can always recover.
#[test]
fn permanent_refusal_persists_and_is_cleared_by_pair_machine() {
    let dir = private_dir();
    let other = Signer::new();
    let agent = Signer::new();
    // Baseline: no refusals.
    {
        let store = Store::open(dir.path()).unwrap();
        assert!(store.refused_machines().unwrap().is_empty());
    }
    // Refuse permanently.
    {
        let mut store = Store::open(dir.path()).unwrap();
        store
            .refuse_machine(&other.public, "Laptop", store::now_secs())
            .unwrap();
        let refused = store.refused_machines().unwrap();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].host_id, super::envelope::key_id(&other.public));
        assert_eq!(refused[0].label, "Laptop");
    }
    // A fresh process (second Store::open on the same directory) still sees it.
    {
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.refused_machines().unwrap().len(), 1);
    }
    // `machine pair` clears the refusal: machines::pair_card chains pair_machine
    // + clear_machine_refusal so the user can always recover from a refusal.
    {
        let mut store = Store::open(dir.path()).unwrap();
        store
            .pair_machine(&other.public, &agent.public, "Laptop", store::now_secs())
            .unwrap();
        // Store-level `pair_machine` on its own does not touch refused_machines.
        assert_eq!(store.refused_machines().unwrap().len(), 1);
        assert!(store
            .clear_machine_refusal(&super::envelope::key_id(&other.public))
            .unwrap());
        assert!(store.refused_machines().unwrap().is_empty());
    }
}

/// Refusal is bound to the exact identity key: a different key under the same
/// label is a fresh candidate, so the startup prompt can offer it again.
#[test]
fn refusal_binds_to_identity_key_not_label() {
    let dir = private_dir();
    let old_key = Signer::new();
    let new_key = Signer::new();
    let mut store = Store::open(dir.path()).unwrap();
    store
        .refuse_machine(&old_key.public, "Coder", store::now_secs())
        .unwrap();
    let refused_ids: Vec<String> = store
        .refused_machines()
        .unwrap()
        .into_iter()
        .map(|m| m.host_id)
        .collect();
    assert!(refused_ids.contains(&super::envelope::key_id(&old_key.public)));
    assert!(
        !refused_ids.contains(&super::envelope::key_id(&new_key.public)),
        "a new key under the same label must be a fresh candidate"
    );
}

// --- Pull-request target eviction ---------------------------------------
//
// The brief (fix/handoff-and-rail PR): a limit must not freeze tracking on
// the host. Instead, a new insert evicts the oldest non-live, discovered
// target it can find — never a signed target in favour of a discovered one,
// never a row of the asking session unless the per-session cap is the one hit.
// Each test seeds a world the previous policy would have refused, inserts
// what the user is actually asking for, and asserts what the user now sees.

fn seed_pr_target_row(
    store: &mut Store,
    session: &str,
    owner: &str,
    repo: &str,
    number: i64,
    added_at: i64,
    signed: bool,
) {
    let (kid, cap, epoch): (Option<&str>, Option<&str>, Option<i64>) = if signed {
        (Some("test-kid"), Some("session.write"), Some(1))
    } else {
        (None, None, None)
    };
    store
        .connection()
        .execute(
            "INSERT INTO session_pr_targets(session_id, owner, repo, number, added_at, kid, dlg, cap, epoch)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)",
            rusqlite::params![session, owner, repo, number, added_at, kid, cap, epoch],
        )
        .unwrap();
}

fn pr_target_count(store: &Store, session: Option<&str>) -> i64 {
    match session {
        Some(s) => store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM session_pr_targets WHERE session_id = ?1",
                [s],
                |r| r.get(0),
            )
            .unwrap(),
        None => store
            .connection()
            .query_row("SELECT COUNT(*) FROM session_pr_targets", [], |r| r.get(0))
            .unwrap(),
    }
}

fn pr_target_exists(store: &Store, session: &str, owner: &str, repo: &str, number: i64) -> bool {
    use rusqlite::OptionalExtension;
    store
        .connection()
        .query_row(
            "SELECT 1 FROM session_pr_targets
             WHERE session_id = ?1 AND owner = ?2 AND repo = ?3 AND number = ?4",
            rusqlite::params![session, owner, repo, number],
            |_| Ok(()),
        )
        .optional()
        .unwrap()
        .is_some()
}

fn insert_local_session(store: &mut Store, dir: &Path, id: &str) {
    store
        .insert_session(
            &sessions::LocalSession {
                session_id: id.into(),
                agent: conversations_core::AgentKind::Claude,
                cwd: dir.to_string_lossy().into_owned(),
                resume_id: None,
                launcher: conversations_core::AgentLauncher::default(),
                adk_statusline: false,
            },
            "signed_start",
        )
        .unwrap();
}

/// 200 rows across many (non-live) sessions. A live session inserts a new
/// discovered target: the oldest non-live row is evicted, the new one lands,
/// the host total stays at 200.
#[test]
fn host_full_discovery_evicts_the_oldest_idle_discovered_row() {
    const PER_HOST: i64 = 200;
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    // Seed 200 discovered rows across 10 non-live sessions. The earliest
    // added_at is on session 0 — the expected victim.
    let non_live: Vec<String> = (0..10)
        .map(|i| format!("00000000-0000-0000-0000-00000000000{i}"))
        .collect();
    for (s, sid) in non_live.iter().enumerate() {
        insert_local_session(&mut store, dir.path(), sid);
        for n in 0..20 {
            let added_at = (s as i64) * 10_000 + n;
            seed_pr_target_row(&mut store, sid, "octo", "repo", n + 1, added_at, false);
        }
    }
    assert_eq!(pr_target_count(&store, None), PER_HOST);
    // The asker is live and has no rows yet.
    let asker = "aaaaaaaa-0000-0000-0000-000000000001";
    insert_local_session(&mut store, dir.path(), asker);
    let live: std::collections::HashSet<String> = [asker.to_string()].into();
    let evicted = store
        .discover_pr_target(asker, "octo", "repo", 999, &live, store::now_secs())
        .unwrap()
        .expect("eviction expected when the host is at the cap");
    assert_eq!(evicted.session, non_live[0]);
    assert_eq!(evicted.number, 1);
    assert!(!evicted.was_signed);
    assert!(!evicted.was_live);
    assert_eq!(evicted.limit, store::PrTargetLimit::PerHost);
    assert!(pr_target_exists(&store, asker, "octo", "repo", 999));
    assert!(!pr_target_exists(&store, &non_live[0], "octo", "repo", 1));
    assert_eq!(
        pr_target_count(&store, None),
        PER_HOST,
        "host total must never exceed the limit after an eviction"
    );
}

/// The asking session itself is at 20 (per-session cap) while the host total
/// is below 200. A new insert evicts within the asking session — the oldest
/// of the asker's own rows — never a bystander session's row.
#[test]
fn session_full_evicts_within_asking_session_only() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let asker = "bbbbbbbb-0000-0000-0000-000000000001";
    let bystander = "cccccccc-0000-0000-0000-000000000002";
    insert_local_session(&mut store, dir.path(), asker);
    insert_local_session(&mut store, dir.path(), bystander);
    // Asker at the per-session cap with discovered rows, oldest = #1.
    for n in 0..20 {
        seed_pr_target_row(&mut store, asker, "octo", "repo", n + 1, n, false);
    }
    // One bystander row, OLDER than any of the asker's, that must NOT move.
    seed_pr_target_row(&mut store, bystander, "octo", "repo", 42, -1_000_000, false);
    let live: std::collections::HashSet<String> = [asker.to_string()].into();
    let evicted = store
        .discover_pr_target(asker, "octo", "repo", 999, &live, store::now_secs())
        .unwrap()
        .expect("per-session eviction expected");
    assert_eq!(evicted.limit, store::PrTargetLimit::PerSession);
    assert_eq!(evicted.session, asker);
    assert_eq!(evicted.number, 1);
    assert!(pr_target_exists(&store, bystander, "octo", "repo", 42));
    assert!(pr_target_exists(&store, asker, "octo", "repo", 999));
    assert!(!pr_target_exists(&store, asker, "octo", "repo", 1));
}

/// A signed target must survive a discovered insert: when every candidate at
/// the host limit is signed, the discovered insert is refused (with a message
/// naming the host limit), not sacrificed against the user's signed intent.
#[test]
fn discovered_insert_refuses_rather_than_evict_a_signed_row() {
    const PER_HOST: i64 = 200;
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let signed_session = "dddddddd-0000-0000-0000-000000000001";
    insert_local_session(&mut store, dir.path(), signed_session);
    for n in 0..PER_HOST {
        seed_pr_target_row(&mut store, signed_session, "octo", "repo", n + 1, n, true);
    }
    assert_eq!(pr_target_count(&store, None), PER_HOST);
    let asker = "eeeeeeee-0000-0000-0000-000000000002";
    insert_local_session(&mut store, dir.path(), asker);
    let live: std::collections::HashSet<String> = [asker.to_string()].into();
    let error = store
        .discover_pr_target(asker, "octo", "repo", 7777, &live, store::now_secs())
        .unwrap_err();
    assert!(
        error.to_string().contains("host limit"),
        "refusal must name the host limit: {error:#}"
    );
    assert_eq!(pr_target_count(&store, None), PER_HOST);
    assert!(!pr_target_exists(&store, asker, "octo", "repo", 7777));
}

/// A new signed target MAY evict a discovered one from another session: the
/// user's explicit intent outweighs transcript discovery. And the non-live
/// session loses its oldest row before a live one does.
#[test]
fn signed_insert_evicts_discovered_before_signed_and_idle_before_live() {
    let dir = private_dir();
    let owner = Signer::new();
    enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    enroll(
        dir.path(),
        "owner",
        &owner,
        &[&format!("session.write:{SESSION}")],
    )
    .ok(); // existing enroll is a no-op for the same ceiling; we only need the key.
    let mut store = Store::open(dir.path()).unwrap();
    let non_live_signed = "11111111-0000-0000-0000-000000000001";
    let live_discovered = "22222222-0000-0000-0000-000000000002";
    let non_live_discovered = "33333333-0000-0000-0000-000000000003";
    for s in [non_live_signed, live_discovered, non_live_discovered] {
        insert_local_session(&mut store, dir.path(), s);
    }
    // Fill the host to 200 with a mix that forces the ranking:
    //   - 1 signed row (never a victim when a discovered one exists),
    //   - 99 live-discovered rows,
    //   - 100 non-live discovered rows (the expected victim pool).
    seed_pr_target_row(&mut store, non_live_signed, "octo", "repo", 1, 0, true);
    for n in 0..99 {
        seed_pr_target_row(
            &mut store,
            live_discovered,
            "octo",
            "repo",
            100 + n,
            100 + n,
            false,
        );
    }
    for n in 0..100 {
        // The non-live discovered rows span added_at 10_000..10_100; the
        // oldest (10_000) is the expected victim.
        seed_pr_target_row(
            &mut store,
            non_live_discovered,
            "octo",
            "repo",
            200 + n,
            10_000 + n,
            false,
        );
    }
    assert_eq!(pr_target_count(&store, None), 200);
    // Asker is a live, locally recorded session making a signed insert.
    let asker = "44444444-0000-0000-0000-000000000004";
    insert_local_session(&mut store, dir.path(), asker);
    let live: std::collections::HashSet<String> = [asker.into(), live_discovered.into()].into();
    let authority = super::cutover::Authority {
        kid: owner.kid.clone(),
        dlg: None,
        session: asker.into(),
        cap: Cap::SessionWrite.as_str().into(),
        epoch: None,
        membership_epoch: None,
        exp: None,
    };
    let evicted = store
        .record_pr_target(
            asker,
            "octo",
            "repo",
            9000,
            Some(&authority),
            &live,
            store::now_secs(),
        )
        .unwrap()
        .expect("signed insert at the host cap must evict one row");
    assert_eq!(evicted.session, non_live_discovered);
    assert_eq!(evicted.number, 200);
    assert!(!evicted.was_live);
    assert!(!evicted.was_signed);
    assert!(pr_target_exists(&store, non_live_signed, "octo", "repo", 1));
    assert!(pr_target_exists(
        &store,
        live_discovered,
        "octo",
        "repo",
        100
    ));
    assert!(!pr_target_exists(
        &store,
        non_live_discovered,
        "octo",
        "repo",
        200
    ));
    assert_eq!(pr_target_count(&store, None), 200);
}

/// Inserting into an already-full table repeatedly must not grow it: the
/// insert+evict transaction is atomic and drops exactly one row per call.
#[test]
fn eviction_is_idempotent_and_the_total_never_exceeds_the_limit() {
    const PER_HOST: i64 = 200;
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let bystander = "55555555-0000-0000-0000-000000000005";
    let asker = "66666666-0000-0000-0000-000000000006";
    insert_local_session(&mut store, dir.path(), bystander);
    insert_local_session(&mut store, dir.path(), asker);
    for n in 0..PER_HOST {
        seed_pr_target_row(&mut store, bystander, "octo", "repo", n + 1, n, false);
    }
    let live: std::collections::HashSet<String> = [asker.into()].into();
    for new in 0..10i64 {
        let number = 10_000 + new;
        store
            .discover_pr_target(
                asker,
                "octo",
                "repo",
                number,
                &live,
                store::now_secs() + new,
            )
            .unwrap()
            .expect("eviction expected on each insert");
        assert_eq!(pr_target_count(&store, None), PER_HOST);
    }
    assert_eq!(pr_target_count(&store, Some(asker)), 10);
    assert_eq!(pr_target_count(&store, Some(bystander)), PER_HOST - 10);
}

/// Below either limit, no eviction happens and nothing else is dropped: the
/// hot path stays unchanged for users who are not at the cap.
#[test]
fn no_limit_hit_means_no_eviction() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let asker = "77777777-0000-0000-0000-000000000007";
    insert_local_session(&mut store, dir.path(), asker);
    let live = std::collections::HashSet::new();
    assert!(store
        .discover_pr_target(asker, "octo", "repo", 1, &live, store::now_secs())
        .unwrap()
        .is_none());
    assert_eq!(pr_target_count(&store, None), 1);
}

// --- Discovery reconciliation across passes -----------------------------
//
// These exercise `reconcile_from_transcript` — the discovery path that
// sync_recorded_inner runs on every background pass. The old code called
// `discover_pr_target` once per URL in the session's transcript; any URL
// beyond the per-session cap evicted a tracked one, and the evicted URL was
// re-discovered on the next pass, rotating the set and wiping per-target
// polling state each round. The reconcile function must be a pure function
// of (transcript, host state): repeated passes change nothing.

fn seed_terminal_prs(dir: &Path, session: &str, urls: &[String]) {
    let history = super::super::history::History::open(dir).unwrap();
    history.remember_prs(session, urls).unwrap();
}

fn pr_urls(count: usize) -> Vec<String> {
    (1..=count)
        .map(|n| format!("https://github.com/octo/repo/pull/{n}"))
        .collect()
}

/// Snapshot of one tracked row — (owner, repo, number, added_at,
/// current_delay_secs, fingerprint, kid). Any rotation resets the tail
/// (added_at onward) to the column defaults, so comparing whole tuples
/// across passes catches it.
type PrSnapshotRow = (
    String,
    String,
    i64,
    i64,
    i64,
    Option<String>,
    Option<String>,
);

/// Snapshot the tracked rows for `session` the way a user would see them in
/// the rail, with the backoff state that would be reset on any rotation.
fn session_pr_snapshot(store: &Store, session: &str) -> Vec<PrSnapshotRow> {
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT owner, repo, number, added_at, current_delay_secs, fingerprint, kid
             FROM session_pr_targets WHERE session_id=?1
             ORDER BY owner, repo, number",
        )
        .unwrap();
    stmt.query_map([session], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
        ))
    })
    .unwrap()
    .map(std::result::Result::unwrap)
    .collect()
}

/// Simulate background-poll outcomes so that each row's `next_poll_at`,
/// `current_delay_secs` and `fingerprint` carry non-default values. A
/// discovery-driven re-insert would reset these; asserting they survive is
/// how the stability test catches rotation.
fn drift_polling_state(store: &mut Store, session: &str) {
    let rows: Vec<(String, String, i64)> = session_pr_snapshot(store, session)
        .into_iter()
        .map(|(o, r, n, _, _, _, _)| (o, r, n))
        .collect();
    for (i, (o, r, n)) in rows.into_iter().enumerate() {
        let fp = format!("fp-{i}");
        store
            .apply_pr_poll_outcome(session, &o, &r, n, Some(&fp), false, store::now_secs())
            .unwrap();
    }
}

/// 25 pull requests in a session's transcript cause the old code to rotate a
/// different 5 on every background pass, resetting polling state each time.
/// After the fix the first pass converges and passes two and three change
/// nothing.
#[test]
fn transcript_longer_than_per_session_cap_is_stable_across_discovery_passes() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let session = "88888888-0000-0000-0000-000000000008";
    insert_local_session(&mut store, dir.path(), session);
    seed_terminal_prs(dir.path(), session, &pr_urls(25));
    drop(store);
    // Pass 1 converges to the newest 20 URLs of the transcript and drifts
    // the per-target polling state so a later re-insert would be loud.
    crate::commands::local_host::github::reconcile_from_transcript(dir.path(), session).unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(pr_target_count(&store, Some(session)), 20);
    let numbers: Vec<i64> = session_pr_snapshot(&store, session)
        .into_iter()
        .map(|row| row.2)
        .collect();
    // "Newest" = last in rowid order = highest PR numbers 6..=25.
    assert_eq!(numbers, (6..=25).collect::<Vec<_>>());
    drift_polling_state(&mut store, session);
    let after_pass_one = session_pr_snapshot(&store, session);
    drop(store);
    // Pass 2 and 3 must observe no churn whatsoever.
    for _ in 0..2 {
        crate::commands::local_host::github::reconcile_from_transcript(dir.path(), session)
            .unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(
            session_pr_snapshot(&store, session),
            after_pass_one,
            "repeated discovery pass must not touch the tracked rows or their polling state",
        );
    }
}

/// Two live sessions whose transcripts together want more than the host
/// cap: discovery still converges to a stable set across passes.
#[test]
fn host_wide_discovery_is_stable_when_live_sessions_exceed_the_cap() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    // Seed eight non-live sessions with 20 discovered rows each so the host
    // starts exactly at the per-host cap (160 + 40 live = well over).
    let non_live: Vec<String> = (0..8)
        .map(|i| format!("bbbbbbbb-0000-0000-0000-00000000000{i}"))
        .collect();
    for (s, sid) in non_live.iter().enumerate() {
        insert_local_session(&mut store, dir.path(), sid);
        for n in 0..20 {
            let added_at = (s as i64) * 10_000 + n;
            seed_pr_target_row(&mut store, sid, "octo", "repo", n + 1, added_at, false);
        }
    }
    assert_eq!(pr_target_count(&store, None), 160);
    // Two live sessions each with a transcript of 21 PRs — deliberately
    // disjoint URLs so both want fresh inserts.
    let live_a = "aaaaaaaa-0000-0000-0000-00000000aaaa";
    let live_b = "aaaaaaaa-0000-0000-0000-00000000bbbb";
    insert_local_session(&mut store, dir.path(), live_a);
    insert_local_session(&mut store, dir.path(), live_b);
    seed_terminal_prs(
        dir.path(),
        live_a,
        &(1..=21)
            .map(|n| format!("https://github.com/octo/alpha/pull/{n}"))
            .collect::<Vec<_>>(),
    );
    seed_terminal_prs(
        dir.path(),
        live_b,
        &(1..=21)
            .map(|n| format!("https://github.com/octo/beta/pull/{n}"))
            .collect::<Vec<_>>(),
    );
    drop(store);
    // Mark the two sessions as live by taking their wrapper locks (the
    // discovery function reads `live_session_ids_sync` at the start of
    // every pass).
    std::fs::create_dir_all(dir.path().join("wrappers")).unwrap();
    let _lock_a = take_wrapper_lock(dir.path(), live_a);
    let _lock_b = take_wrapper_lock(dir.path(), live_b);
    crate::commands::local_host::github::reconcile_from_transcript(dir.path(), live_a).unwrap();
    crate::commands::local_host::github::reconcile_from_transcript(dir.path(), live_b).unwrap();
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(
        pr_target_count(&store, None),
        200,
        "host total never exceeds the per-host cap"
    );
    let mut store = Store::open(dir.path()).unwrap();
    drift_polling_state(&mut store, live_a);
    drift_polling_state(&mut store, live_b);
    let after_a = session_pr_snapshot(&store, live_a);
    let after_b = session_pr_snapshot(&store, live_b);
    let after_non_live_totals: Vec<i64> = non_live
        .iter()
        .map(|s| pr_target_count(&store, Some(s)))
        .collect();
    drop(store);
    for _ in 0..2 {
        crate::commands::local_host::github::reconcile_from_transcript(dir.path(), live_a).unwrap();
        crate::commands::local_host::github::reconcile_from_transcript(dir.path(), live_b).unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(session_pr_snapshot(&store, live_a), after_a);
        assert_eq!(session_pr_snapshot(&store, live_b), after_b);
        let totals: Vec<i64> = non_live
            .iter()
            .map(|s| pr_target_count(&store, Some(s)))
            .collect();
        assert_eq!(
            totals, after_non_live_totals,
            "non-live sessions must not oscillate: a drained row stays drained",
        );
        assert_eq!(pr_target_count(&store, None), 200);
    }
}

/// A non-live session's discovered rows drain when a live session wants a
/// new pull request and the host is at the cap — repeated passes keep the
/// drained row drained.
#[test]
fn non_live_sessions_drain_for_a_live_session_but_do_not_rotate() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let non_live = "11111111-0000-0000-0000-000000000001";
    insert_local_session(&mut store, dir.path(), non_live);
    for n in 0..200i64 {
        seed_pr_target_row(&mut store, non_live, "octo", "repo", n + 1, n, false);
    }
    assert_eq!(pr_target_count(&store, None), 200);
    let live = "22222222-0000-0000-0000-000000000002";
    insert_local_session(&mut store, dir.path(), live);
    seed_terminal_prs(
        dir.path(),
        live,
        &[String::from("https://github.com/octo/other/pull/42")],
    );
    drop(store);
    std::fs::create_dir_all(dir.path().join("wrappers")).unwrap();
    let _lock = take_wrapper_lock(dir.path(), live);
    for _ in 0..3 {
        crate::commands::local_host::github::reconcile_from_transcript(dir.path(), live).unwrap();
    }
    let store = Store::open(dir.path()).unwrap();
    assert!(pr_target_exists(&store, live, "octo", "other", 42));
    assert_eq!(pr_target_count(&store, None), 200);
    assert_eq!(
        pr_target_count(&store, Some(non_live)),
        199,
        "exactly one row drains, and only once — repeated passes do not drain more",
    );
}

/// A signed target that sits inside the per-session cap stays put across
/// discovery passes and never causes a discovery-driven rotation. The
/// signed row evicts an older discovered one; the next pass must not try
/// to bring it back.
#[test]
fn signed_target_at_the_session_cap_survives_discovery_without_rotation() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let session = "33333333-0000-0000-0000-000000000003";
    insert_local_session(&mut store, dir.path(), session);
    seed_terminal_prs(dir.path(), session, &pr_urls(25));
    drop(store);
    // Pass 1 — fills the session's discovered set with URLs 6..=25.
    crate::commands::local_host::github::reconcile_from_transcript(dir.path(), session).unwrap();
    // The user signs a pr.sync for a 26th URL not in the transcript. That
    // goes through `record_pr_target` — which evicts one discovered row
    // (the oldest), the signed-admission rule.
    let mut store = Store::open(dir.path()).unwrap();
    let owner = Signer::new();
    enroll(dir.path(), "owner", &owner, &["session.start"]).unwrap();
    let authority = super::cutover::Authority {
        kid: owner.kid.clone(),
        dlg: None,
        session: session.into(),
        cap: Cap::SessionWrite.as_str().into(),
        epoch: None,
        membership_epoch: None,
        exp: None,
    };
    let live: std::collections::HashSet<String> = [session.to_string()].into();
    store
        .record_pr_target(session, "octo", "signed", 999, Some(&authority), &live, 0)
        .unwrap()
        .expect("per-session cap forces eviction of one discovered row");
    assert!(pr_target_exists(&store, session, "octo", "signed", 999));
    drift_polling_state(&mut store, session);
    let after_sign = session_pr_snapshot(&store, session);
    drop(store);
    // Discovery pass after the sign MUST NOT try to bring back the
    // discovered row the sign displaced.
    for _ in 0..3 {
        crate::commands::local_host::github::reconcile_from_transcript(dir.path(), session)
            .unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(
            session_pr_snapshot(&store, session),
            after_sign,
            "discovery after a signed insert must not rotate the row it displaced",
        );
    }
}

/// A newly mentioned PR in a long session enters the tracked set, and the
/// one that leaves is the one the rule names (the oldest tracked
/// discovered row — the lowest PR number that was previously inside the
/// newest-20 window).
#[test]
fn newly_mentioned_pull_request_enters_the_rail_and_oldest_leaves() {
    let dir = private_dir();
    let mut store = Store::open(dir.path()).unwrap();
    let session = "44444444-0000-0000-0000-000000000004";
    insert_local_session(&mut store, dir.path(), session);
    seed_terminal_prs(dir.path(), session, &pr_urls(25));
    drop(store);
    crate::commands::local_host::github::reconcile_from_transcript(dir.path(), session).unwrap();
    // The agent emits a new URL; `history.remember_prs` appends it.
    let new_url = String::from("https://github.com/octo/repo/pull/777");
    seed_terminal_prs(dir.path(), session, &[new_url]);
    crate::commands::local_host::github::reconcile_from_transcript(dir.path(), session).unwrap();
    let store = Store::open(dir.path()).unwrap();
    let numbers: Vec<i64> = session_pr_snapshot(&store, session)
        .into_iter()
        .map(|row| row.2)
        .collect();
    // Rule: keep the newest 20 by transcript rowid order. The oldest of the
    // previously kept window (PR 6) leaves; the just-appended PR 777 enters.
    assert!(numbers.contains(&777), "newly mentioned PR must appear");
    assert!(
        !numbers.contains(&6),
        "the oldest row in the previous window leaves",
    );
    assert_eq!(numbers.len(), 20);
}

/// Hold a wrapper-lock file open on `dir/wrappers/<session>.lock` so
/// `live_session_ids_sync` reports `session` as live. Dropping the handle
/// releases the lock. The lock format matches the wrapper's
/// `LockProbe::Held` check in `protocol.rs`.
fn take_wrapper_lock(dir: &Path, session: &str) -> std::fs::File {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;
    let path = dir.join("wrappers").join(format!("{session}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "could not take the wrapper lock");
    // Write our pid so the wrapper owner probe can read it.
    use std::io::Write;
    let mut file_ref = &file;
    writeln!(file_ref, "{}", std::process::id()).unwrap();
    file
}

/// `clear_machine_refusal` reports whether a row was removed.
#[test]
fn clearing_a_refusal_reports_whether_anything_was_removed() {
    let dir = private_dir();
    let signer = Signer::new();
    let host_id = super::envelope::key_id(&signer.public);
    let mut store = Store::open(dir.path()).unwrap();
    assert!(!store.clear_machine_refusal(&host_id).unwrap());
    store
        .refuse_machine(&signer.public, "Server", store::now_secs())
        .unwrap();
    assert!(store.clear_machine_refusal(&host_id).unwrap());
    assert!(!store.clear_machine_refusal(&host_id).unwrap());
}
