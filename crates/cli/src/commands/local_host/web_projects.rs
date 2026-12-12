//! Owner-local project metadata. Session contents and authority stay in their own stores.
use super::super::history::{validate_title, History};
use super::*;
#[cfg(test)]
use conversations_core::Project;
use conversations_core::ProjectColor;
use rusqlite::OptionalExtension;

use super::super::projects::Projects;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectInput {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    color: Option<ProjectColor>,
}
struct ValidatedProjectInput<'a> {
    id: Option<&'a str>,
    name: &'a str,
    description: Option<&'a str>,
    color: Option<ProjectColor>,
}
impl ProjectInput {
    fn validated(&self) -> Result<ValidatedProjectInput<'_>> {
        if let Some(id) = self.id.as_deref() {
            anyhow::ensure!(
                authz::envelope::valid_session_id(id),
                "project id must be a lowercase UUID"
            );
        }
        let name = validate_title(&self.name)?.context("project name must not be empty")?;
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(desc) = description {
            anyhow::ensure!(desc.len() <= 4096, "project description is too long");
        }
        Ok(ValidatedProjectInput {
            id: self.id.as_deref(),
            name,
            description,
            color: self.color,
        })
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Membership {
    project_id: Option<String>,
}
async fn blocking(f: impl FnOnce() -> Result<Response> + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(response)) => response,
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not access local project metadata.",
        ),
    }
}
pub(super) async fn list(State(state): State<Arc<WebState>>) -> Response {
    blocking(move || {
        Ok(Json(json!({"projects":Projects::open(&state.dir)?.list()?})).into_response())
    })
    .await
}
pub(super) async fn create(
    State(state): State<Arc<WebState>>,
    Json(input): Json<ProjectInput>,
) -> Response {
    if let Err(reason) = input.validated() {
        return error(StatusCode::BAD_REQUEST, &reason.to_string());
    }
    blocking(move || {
        let valid = input.validated()?;
        Ok((
            StatusCode::CREATED,
            Json(Projects::open(&state.dir)?.create_with_id(
                valid.id,
                valid.name,
                valid.description,
                valid.color,
            )?),
        )
            .into_response())
    })
    .await
}
pub(super) async fn detail(
    State(state): State<Arc<WebState>>,
    RoutePath(id): RoutePath<String>,
) -> Response {
    blocking(move || {
        let projects=Projects::open(&state.dir)?;
        let Some(mut project)=projects.get(&id)? else {return Ok(error(StatusCode::NOT_FOUND,"Unknown local project."));};
        let store=Store::open(&state.dir)?;
        let history=History::open(&state.dir)?;
        let mut sessions=Vec::new();
        for id in projects.members(&id)? {
            let Some(session)=store.session(&id)? else {continue;};
            let summary=history.summary(&id)?;
            let title=summary.title.unwrap_or_else(||format!("{} · {}",session.agent.as_str(),Path::new(&session.cwd).file_name().and_then(|name|name.to_str()).unwrap_or("Local session")));
            sessions.push((summary.last_updated,json!({"id":id,"title":title,"git_branch":null,"project_path":session.cwd,"visibility":"private"})));
        }
        sessions.sort_by_key(|row| std::cmp::Reverse(row.0));
        project.session_count=sessions.len();
        let sessions:Vec<_>=sessions.into_iter().map(|(_,session)|session).collect();
        Ok(Json(json!({"project":project,"sessions":sessions})).into_response())
    }).await
}
pub(super) async fn update(
    State(state): State<Arc<WebState>>,
    RoutePath(id): RoutePath<String>,
    Json(input): Json<ProjectInput>,
) -> Response {
    if let Err(reason) = input.validated() {
        return error(StatusCode::BAD_REQUEST, &reason.to_string());
    }
    blocking(move || {
        let projects = Projects::open(&state.dir)?;
        let valid = input.validated()?;
        let Some(updated) = projects.update(&id, valid.name, valid.description, valid.color)?
        else {
            return Ok(error(StatusCode::NOT_FOUND, "Unknown local project."));
        };
        Ok(Json(updated).into_response())
    })
    .await
}
pub(super) async fn delete(
    State(state): State<Arc<WebState>>,
    RoutePath(id): RoutePath<String>,
) -> Response {
    let dir = state.dir.clone();
    let deleted = tokio::task::spawn_blocking(move || Projects::open(&dir)?.delete(&id)).await;
    match deleted {
        Ok(Ok(true)) => {
            let _ = super::super::request(&state.dir, ClientMessage::AuthorityChanged).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Ok(false)) => error(StatusCode::NOT_FOUND, "Unknown local project."),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not access local project metadata.",
        ),
    }
}
pub(super) async fn membership(
    State(state): State<Arc<WebState>>,
    RoutePath(id): RoutePath<String>,
) -> Response {
    if !authz::envelope::valid_session_id(&id) {
        return error(StatusCode::BAD_REQUEST, "Invalid session id.");
    }
    blocking(move || {
        if Store::open(&state.dir)?.session(&id)?.is_none() {
            return Ok(error(StatusCode::NOT_FOUND, "Unknown local session."));
        }
        let project_id: Option<String> = Projects::open(&state.dir)?
            .conn
            .query_row(
                "SELECT project_id FROM project_sessions WHERE session_id=?1",
                [&id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(Json(json!({"project_id":project_id})).into_response())
    })
    .await
}
pub(super) async fn assign(
    State(state): State<Arc<WebState>>,
    RoutePath(id): RoutePath<String>,
    Json(input): Json<Membership>,
) -> Response {
    if !authz::envelope::valid_session_id(&id) {
        return error(StatusCode::BAD_REQUEST, "Invalid session id.");
    }
    let dir = state.dir.clone();
    let project_id = input.project_id.clone();
    let updated =
        tokio::task::spawn_blocking(move || -> Result<Result<(), (StatusCode, &'static str)>> {
            if Store::open(&dir)?.session(&id)?.is_none() {
                return Ok(Err((StatusCode::NOT_FOUND, "Unknown local session.")));
            }
            let mut projects = Projects::open(&dir)?;
            if let Some(project) = &project_id {
                if projects.get(project)?.is_none() {
                    return Ok(Err((StatusCode::BAD_REQUEST, "Unknown local project.")));
                }
            }
            projects.assign(&id, project_id.as_deref())?;
            Ok(Ok(()))
        })
        .await;
    match updated {
        Ok(Ok(Ok(()))) => {
            let _ = super::super::request(&state.dir, ClientMessage::AuthorityChanged).await;
            Json(json!({"project_id":input.project_id})).into_response()
        }
        Ok(Ok(Err((code, msg)))) => error(code, msg),
        _ => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not access local project metadata.",
        ),
    }
}
/// This local host has no LLM service configured. The shared UI already handles that capability.
pub(super) async fn llm_status() -> Json<Value> {
    Json(json!({"enabled":false,"model":null}))
}

#[cfg(test)]
mod tests {
    use super::super::super::authz::sessions::LocalSession;
    use super::super::super::history::Source;
    use super::*;
    use conversations_core::{AgentKind, AgentLauncher};
    use std::os::unix::fs::PermissionsExt;
    #[tokio::test]
    async fn local_project_crud_and_membership_are_persistent_owner_only_and_never_change_sessions()
    {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let record = LocalSession {
            session_id: session.clone(),
            agent: AgentKind::Claude,
            cwd: "/actual/local/project".into(),
            resume_id: Some(session.clone()),
            launcher: AgentLauncher::Opencode,
            adk_statusline: false,
        };
        store.insert_session(&record, "adopted").unwrap();
        let message=conversations_core::parse_line(&json!({"type":"user","uuid":"turn1","message":{"role":"user","content":"Original private prompt"}})).unwrap();
        History::open(dir.path())
            .unwrap()
            .ingest(
                &session,
                &Source {
                    agent: AgentKind::Claude,
                    native_id: session.clone(),
                    origin: "local".into(),
                },
                std::slice::from_ref(&message),
            )
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = super::WebState::for_test(
            dir.path(),
            "https://example.com",
            port,
            "test-project-owner",
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, super::super::router(state))
                .await
                .unwrap();
        });
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();
        let request = |method, path: &str| {
            client
                .request(method, format!("{base}{path}"))
                .header("Origin", &base)
                .header("Cookie", "ac_local_owner=test-project-owner")
        };
        assert_eq!(
            client
                .get(format!("{base}/api/projects"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            client
                .post(format!("{base}/api/projects"))
                .header("Cookie", "ac_local_owner=test-project-owner")
                .header("Origin", "https://evil.example")
                .json(&json!({"name":"Forbidden"}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let mut ids = Vec::new();
        for name in ["First project", "Second project"] {
            let response = request(reqwest::Method::POST, "/api/projects")
                .json(&json!({"name":name,"description":"Local grouping"}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 201);
            let project: Project = response.json().await.unwrap();
            assert_eq!(project.owner_email, None);
            ids.push(project.id);
        }
        let member_url = format!("/api/sessions/{session}/project");
        for (target, other) in [(&ids[0], &ids[1]), (&ids[1], &ids[0])] {
            assert_eq!(
                request(reqwest::Method::PUT, &member_url)
                    .json(&json!({"project_id":target}))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                200
            );
            let membership: Value = request(reqwest::Method::GET, &member_url)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(membership["project_id"], *target);
            let detail: Value = request(reqwest::Method::GET, &format!("/api/projects/{target}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(detail["project"]["session_count"], 1);
            assert_eq!(detail["sessions"][0]["id"], session);
            assert_eq!(detail["sessions"][0]["visibility"], "private");
            assert!(detail["sessions"][0].get("uploaded_by").is_none());
            let other: Value = request(reqwest::Method::GET, &format!("/api/projects/{other}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(other["project"]["session_count"], 0);
        }
        let unknown = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            request(
                reqwest::Method::PUT,
                &format!("/api/sessions/{unknown}/project")
            )
            .json(&json!({"project_id":ids[0]}))
            .send()
            .await
            .unwrap()
            .status(),
            404
        );
        assert_eq!(
            request(reqwest::Method::PUT, &member_url)
                .json(&json!({"project_id":unknown}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let renamed: Project = request(reqwest::Method::PUT, &format!("/api/projects/{}", ids[1]))
            .json(&json!({"name":"Updated project","description":"Updated description","color":"violet"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(renamed.name, "Updated project");
        assert_eq!(renamed.color, Some(ProjectColor::Violet));
        assert_eq!(renamed.session_count, 1);
        let sessions_with_projects: Value =
            request(reqwest::Method::GET, "/api/local/sessions?projects=true")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert_eq!(sessions_with_projects["sessions"][0]["project_id"], ids[1]);
        let sessions_without_projects: Value = request(reqwest::Method::GET, "/api/local/sessions")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(sessions_without_projects["sessions"][0]
            .get("project_id")
            .is_none());
        assert_eq!(
            request(
                reqwest::Method::DELETE,
                &format!("/api/projects/{}", ids[1])
            )
            .send()
            .await
            .unwrap()
            .status(),
            204
        );
        assert_eq!(
            request(reqwest::Method::GET, &format!("/api/projects/{}", ids[1]))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        let list: Value = request(reqwest::Method::GET, "/api/projects")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["projects"].as_array().unwrap().len(), 1);
        assert!(Projects::open(dir.path())
            .unwrap()
            .members(&ids[1])
            .unwrap()
            .is_empty());
        assert_eq!(store.session(&session).unwrap(), Some(record));
        assert!(store.session(&unknown).unwrap().is_none());
        assert_eq!(
            History::open(dir.path())
                .unwrap()
                .messages(&session, 10)
                .unwrap(),
            vec![message]
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("projects.db"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        task.abort();
    }

    #[tokio::test]
    async fn local_project_grants_endpoints_add_list_and_remove_project_access() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let _store = Store::open(dir.path()).unwrap();
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let (kid, _) = authz::enroll_from_cli(
            dir.path(),
            "agent",
            "ed25519",
            &STANDARD.encode(pair.public_key().as_ref()),
            "alex@acme.dev: Chrome",
            &[
                "ceiling:history.read".into(),
                "ceiling:session.write".into(),
            ],
        )
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = super::WebState::for_test(
            dir.path(),
            "https://example.com",
            port,
            "test-project-grants",
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, super::super::router(state))
                .await
                .unwrap();
        });
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();
        let request = |method, path: &str| {
            client
                .request(method, format!("{base}{path}"))
                .header("Origin", &base)
                .header("Cookie", "ac_local_owner=test-project-grants")
        };

        let explicit_id = uuid::Uuid::new_v4().to_string();
        let created: Project = request(reqwest::Method::POST, "/api/projects")
            .json(&json!({"id": explicit_id, "name": "Shared local"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(created.id, explicit_id);

        let add: Value = request(
            reqwest::Method::POST,
            &format!("/api/local/projects/{explicit_id}/grants/add"),
        )
        .json(&json!({"recipient": kid, "caps": ["history.read", "session.write"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(add["status"], "executed");

        let listed: Value = request(
            reqwest::Method::GET,
            &format!("/api/local/projects/{explicit_id}/grants"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let scope = authz::envelope::project_grant_scope(&explicit_id);
        let creds = listed["credentials"].as_array().unwrap();
        let alex = creds.iter().find(|c| c["kid"] == kid).unwrap();
        let grants = alex["grants"].as_array().unwrap();
        assert_eq!(grants.len(), 2);
        assert!(grants.iter().all(|g| g["session"] == scope));

        let remove: Value = request(
            reqwest::Method::POST,
            &format!("/api/local/projects/{explicit_id}/grants/remove"),
        )
        .json(&json!({"recipient": kid, "caps": ["session.write"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(remove["status"], "executed");

        let listed_after: Value = request(
            reqwest::Method::GET,
            &format!("/api/local/projects/{explicit_id}/grants"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let alex_after = listed_after["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kid"] == kid)
            .unwrap();
        assert_eq!(alex_after["grants"].as_array().unwrap().len(), 1);
        assert_eq!(alex_after["grants"][0]["cap"], "history.read");

        // Refuses local grant-add when a delete is pending in project_sync_pending
        // (even before projects.db replay completes).
        {
            let store = Store::open(dir.path()).unwrap();
            store
                .connection()
                .execute(
                    "INSERT INTO project_sync_pending(kind, target_id, project_id) VALUES('delete', ?1, NULL)",
                    [&explicit_id],
                )
                .unwrap();
        }
        let refused: Value = request(
            reqwest::Method::POST,
            &format!("/api/local/projects/{explicit_id}/grants/add"),
        )
        .json(&json!({"recipient": kid, "caps": ["session.write"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(refused["status"], "refused");

        task.abort();
    }
}
