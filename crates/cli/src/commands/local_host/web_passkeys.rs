//! The owner-cookie equivalent of the restricted private-channel key ceremony.
use super::super::authz::passkey::{self, PasskeyRequest, PasskeyResponse};
use super::*;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    EnrollStart {
        label: String,
        kind: String,
        grants: Vec<String>,
    },
    Pending,
    Approve {
        cred_id: String,
    },
    Vouch {
        for_host: String,
        challenge: String,
        cred_id: String,
    },
}

pub(super) async fn operate(
    State(state): State<Arc<WebState>>,
    Json(request): Json<Request>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || -> Result<String> {
        let dir = &state.dir;
        if let Request::Vouch {
            for_host,
            challenge,
            cred_id,
        } = request
        {
            return Ok(serde_json::to_string(&passkey::vouch(
                &mut Store::open(dir)?,
                &for_host,
                &challenge,
                &cred_id,
            )?)?);
        }
        let request = match request {
            Request::EnrollStart {
                label,
                kind,
                grants,
            } => PasskeyRequest::EnrollStart {
                label,
                kind,
                grants,
            },
            Request::Pending => PasskeyRequest::Pending,
            Request::Approve { cred_id } => PasskeyRequest::Approve {
                cred_id,
                remote_approval: false,
            },
            Request::Vouch { .. } => unreachable!(),
        };
        match passkey::handle_channel(dir, &state.server, request, authz::store::now_secs(), None)?
        {
            PasskeyResponse::Started { challenge, options } => {
                let descriptor = authz::attest::descriptor(dir)?;
                let link =
                    passkey::enrollment_link(&state.server, &descriptor, &challenge, &options)?;
                Ok(serde_json::to_string(&json!({ "link": link }))?)
            }
            PasskeyResponse::Pending { pending } => Ok(serde_json::to_string(&pending)?),
            PasskeyResponse::Approved { cred_id } => {
                Ok(serde_json::to_string(&json!({ "cred_id": cred_id }))?)
            }
            _ => anyhow::bail!("Unexpected key ceremony response."),
        }
    })
    .await;
    let (status, detail) = match result {
        Ok(Ok(detail)) => ("executed", detail),
        Ok(Err(error)) => ("refused", error.to_string()),
        Err(_) => ("failed", "Could not complete key ceremony.".into()),
    };
    Json(json!({ "status": status, "detail": detail, "body": null })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use webauthn_authenticator_rs::{
        softpasskey::SoftPasskey, AuthenticatorBackend, WebauthnAuthenticator,
    };
    use webauthn_rs::prelude::{CreationChallengeResponse, Url};

    const SERVER: &str = "https://conversations.kubemaster.com";
    const OLD_SERVER: &str = "https://conversations.arrakis.dev";
    const LEGACY_SETTINGS: &str = r#"{"webauthn":{"rp_id":"conversations.arrakis.dev","origins":["https://conversations.arrakis.dev"]}}"#;

    fn finish(dir: &Path, challenge: String, response: Value) -> Result<PasskeyResponse> {
        passkey::handle(
            dir,
            SERVER,
            PasskeyRequest::EnrollFinish {
                challenge,
                response,
                vouch: None,
            },
            None,
            authz::store::now_secs(),
        )
    }

    fn register(dir: &Path, challenge: String, options: Value) -> String {
        let options: CreationChallengeResponse = serde_json::from_value(options).unwrap();
        let response = SoftPasskey::new(true)
            .do_registration(Url::parse(SERVER).unwrap(), options)
            .unwrap();
        let PasskeyResponse::Registered { cred_id, .. } =
            finish(dir, challenge, serde_json::to_value(response).unwrap()).unwrap()
        else {
            panic!("registration failed")
        };
        cred_id
    }

    #[test]
    fn startup_reports_and_preserves_passkeys_from_another_domain() {
        use super::super::super::settings::Settings;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = Store::open(dir.path()).unwrap();
        let conn = store.connection();
        for (id, auth, rp, revoked_at) in [
            ("old1", "passkey", Some("conversations.arrakis.dev"), None),
            ("old2", "passkey", Some("conversations.arrakis.dev"), None),
            (
                "revoked",
                "passkey",
                Some("conversations.arrakis.dev"),
                Some(1),
            ),
            (
                "current",
                "passkey",
                Some("conversations.kubemaster.com"),
                None,
            ),
            ("fingerprint", "raw_key", None, None),
        ] {
            conn.execute(
                "INSERT INTO credentials(cred_id, kind, alg, public_key, label, ceiling, approved_at, auth, rp_id, revoked_at)
                 VALUES(?1, 'owner', 'es256', X'00', ?1, '', 1, ?2, ?3, ?4)",
                rusqlite::params![id, auth, rp, revoked_at],
            ).unwrap();
        }
        for parent in ["old1", "current"] {
            conn.execute(
                "INSERT INTO delegations(dlg_id, parent_cred, browser_kid, browser_pub, alg, caps, issued_at, not_after)
                 VALUES(?1, ?1, 'browser', X'00', 'es256', '', 1, ?2)",
                rusqlite::params![parent, authz::store::now_secs() + 60],
            ).unwrap();
        }
        let settings = serde_json::from_str::<Settings>(LEGACY_SETTINGS).unwrap();
        let mut notices = Vec::new();
        passkey::startup(&store, SERVER, Some(&settings), &mut notices).unwrap();
        let notices = String::from_utf8(notices).unwrap();
        let lines: Vec<_> = notices.lines().collect();
        assert_eq!(lines.len(), 2, "{notices}");
        assert!(
            lines[0].contains("Ignoring legacy WebAuthn settings"),
            "{notices}"
        );
        assert!(lines[0].contains(SERVER), "{notices}");
        assert!(lines[1].starts_with("2 approved passkeys"), "{notices}");
        assert!(lines[1].contains("Enroll and approve"), "{notices}");
        let count = |sql| conn.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM credentials"), 5);
        assert_eq!(
            count("SELECT COUNT(*) FROM credentials WHERE revoked_at IS NULL"),
            4
        );
        assert_eq!(count("SELECT COUNT(*) FROM delegations"), 2);
        assert_eq!(count("SELECT COUNT(*) FROM delegations WHERE revoked_at IS NULL AND parent_cred = 'current'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM delegations WHERE revoked_at IS NOT NULL AND parent_cred = 'old1'"), 1);

        // Even a legacy value that could be a valid parent-domain RP was
        // indistinguishable from generated settings, so it supplies no override.
        let parent = serde_json::from_str::<Settings>(
            r#"{"webauthn":{"rp_id":"kubemaster.com","origins":["https://conversations.kubemaster.com"]}}"#,
        ).unwrap();
        let mut notices = Vec::new();
        passkey::startup(&store, SERVER, Some(&parent), &mut notices).unwrap();
        assert!(String::from_utf8(notices)
            .unwrap()
            .starts_with("Ignoring legacy WebAuthn settings"));
        let (web, rp) =
            passkey::relying_party("https://conversations.kubemaster.com:8443").unwrap();
        assert_eq!(rp, "conversations.kubemaster.com");
        assert_eq!(
            web.get_allowed_origins(),
            &[Url::parse("https://conversations.kubemaster.com:8443").unwrap()]
        );
    }

    #[test]
    fn local_key_ceremony_requires_owner_cookie_and_approves_only_session_keys() {
        if !super::super::super::test_support::isolated(
            "commands::local_host::web::passkeys::tests::local_key_ceremony_requires_owner_cookie_and_approves_only_session_keys", &[],
        ) { return; }
        std::fs::write(
            super::super::super::settings::Settings::path().unwrap(),
            LEGACY_SETTINGS,
        )
        .unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let dir = tempfile::tempdir().unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            authz::host_id(dir.path()).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");
            let state = WebState::for_test(dir.path(), SERVER, port, "fixture");
            let server = tokio::spawn(async move { axum::serve(listener, super::super::router(state)).await.unwrap(); });
            let client = reqwest::Client::new();
            let endpoint = format!("{base}/api/local/passkeys");
            let post = |body: Value| client.post(&endpoint).header("Origin", &base)
                .header("Cookie", "ac_local_owner=fixture").json(&body);
            assert_eq!(client.post(&endpoint).header("Origin", &base).json(&json!({"op":"pending"})).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
            assert_eq!(client.post(&endpoint).header("Origin", "https://evil.test").header("Cookie", "ac_local_owner=fixture").json(&json!({"op":"pending"})).send().await.unwrap().status(), StatusCode::FORBIDDEN);
            let session = uuid::Uuid::new_v4().to_string();
            for bad in [json!({"op":"enroll_start","label":"x","kind":"owner","grants":["history.read"]}), json!({"op":"enroll_start","label":"x","kind":"agent","grants":["passkey.manage"]})] {
                let result: Value = post(bad).send().await.unwrap().json().await.unwrap();
                assert_eq!(result["status"], "refused");
            }
            let start = || async {
                let result: Value = post(json!({"op":"enroll_start","label":"Colleague","kind":"agent","grants":[format!("session.write:{session}"),format!("history.read:{session}")]})).send().await.unwrap().json().await.unwrap();
                assert_eq!(result["status"], "executed", "{result}");
                let detail: Value = serde_json::from_str(result["detail"].as_str().unwrap()).unwrap();
                let link = reqwest::Url::parse(detail["link"].as_str().unwrap()).unwrap();
                assert_eq!(link.origin().ascii_serialization(), SERVER);
                let fields: std::collections::HashMap<_, _> =
                    url::form_urlencoded::parse(link.fragment().unwrap().as_bytes()).into_owned().collect();
                let options: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&fields["options"]).unwrap()).unwrap();
                assert_eq!(options["publicKey"]["rp"]["id"], "conversations.kubemaster.com");
                (fields["challenge"].clone(), options)
            };
            let (challenge, options) = start().await;
            let options: CreationChallengeResponse = serde_json::from_value(options).unwrap();
            // Bypass the browser's RP check to exercise the host's exact-origin check
            // with the current RP ID and the old server in clientDataJSON.
            let wrong = SoftPasskey::new(true).perform_register(
                Url::parse(OLD_SERVER).unwrap(), options.public_key, 30_000,
            ).unwrap();
            let error = finish(dir.path(), challenge, serde_json::to_value(wrong).unwrap()).unwrap_err();
            assert!(error.to_string().contains("relying party origin does not match"), "{error:#}");
            let (challenge, options) = start().await;
            let id = register(dir.path(), challenge, options);
            let pending: Value = post(json!({"op":"pending"})).send().await.unwrap().json().await.unwrap();
            let offers: Value = serde_json::from_str(pending["detail"].as_str().unwrap()).unwrap();
            assert_eq!(offers[0]["cred_id"], id);
            assert_eq!(Store::open(dir.path()).unwrap().connection().query_row("SELECT COUNT(*) FROM credentials", [], |r| r.get::<_,i64>(0)).unwrap(),0);
            let approved: Value = post(json!({"op":"approve","cred_id":id})).send().await.unwrap().json().await.unwrap();
            assert_eq!(approved["status"], "executed", "{approved}");
            let store = Store::open(dir.path()).unwrap();
            assert_eq!(store.connection().query_row("SELECT COUNT(*) FROM grants WHERE cred_id=?1 AND session_id=?2 AND cap='session.write'", rusqlite::params![id,session], |r| r.get::<_,i64>(0)).unwrap(),1);
            let (web, rp) = passkey::relying_party(SERVER).unwrap();
            let PasskeyResponse::Started{challenge,options} = passkey::enroll_start(&mut Store::open(dir.path()).unwrap(),&web,&rp,"Local owner","owner", &["passkey.manage".into()],authz::store::now_secs()).unwrap() else {panic!("no start")};
            let owner_id = register(dir.path(), challenge, options);
            let refused: Value = post(json!({"op":"approve","cred_id":owner_id})).send().await.unwrap().json().await.unwrap();
            assert_eq!(refused["status"], "refused");
            assert_eq!(store.connection().query_row("SELECT COUNT(*) FROM pending_credentials WHERE cred_id=?1", [&owner_id], |r| r.get::<_,i64>(0)).unwrap(),1);
            let vouch: Value = post(json!({"op":"vouch","for_host":"A".repeat(43),"challenge":"ab".repeat(16),"cred_id":id})).send().await.unwrap().json().await.unwrap();
            assert_eq!(vouch["status"],"executed");
            let proof: Value = serde_json::from_str(vouch["detail"].as_str().unwrap()).unwrap();
            let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
            let payload = b64.decode(proof["statement"]["p"].as_str().unwrap()).unwrap();
            let mut signed = conversations_core::host_relay::HOST_DOMAIN.to_vec(); signed.extend_from_slice(&payload);
            ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, b64.decode(proof["host_key"].as_str().unwrap()).unwrap())
                .verify(&signed, &b64.decode(proof["statement"]["s"].as_str().unwrap()).unwrap()).unwrap();
            let refused: Value = post(json!({"op":"vouch","for_host":"bad","challenge":"ab".repeat(16),"cred_id":id})).send().await.unwrap().json().await.unwrap();
            assert_eq!(refused["status"],"refused");
            server.abort();
        });
    }
}
