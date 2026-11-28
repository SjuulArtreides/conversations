//! Native tool-call identity for OpenCode's shared, location-scoped MCP process.
use super::messaging::MessagingClient;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::fs;

fn native_id(native: &str) -> Result<()> {
    ensure!(
        native.starts_with("ses_")
            && native.len() > 4
            && native.len() <= 256
            && native
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
        "missing or invalid OpenCode native session context"
    );
    Ok(())
}

fn registry() -> Result<Connection> {
    let directory = dirs::data_dir()
        .context("Could not locate personal application data")?
        .join("arrakis-conversations/opencode-context");
    fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(directory.join("bindings.sqlite"))?;
        fs::set_permissions(
            directory.join("bindings.sqlite"),
            fs::Permissions::from_mode(0o600),
        )?;
    }
    let db = Connection::open(directory.join("bindings.sqlite"))?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS bindings (
        origin TEXT NOT NULL, native TEXT NOT NULL, source TEXT NOT NULL,
        PRIMARY KEY(origin,native))",
    )?;
    Ok(db)
}

/// Called only by the bridge after its explicit native binding succeeds, while
/// holding that source's delivery lock. No directory/newest-session inference.
pub(crate) async fn register_native(client: &MessagingClient, native: &str) -> Result<()> {
    native_id(native)?;
    ensure!(
        client.native_session_id().await? == native,
        "OpenCode source native identity changed"
    );
    uuid::Uuid::parse_str(client.session_id()).context("invalid Conversations source identity")?;
    let mut db = registry()?;
    let transaction = db.transaction()?;
    transaction.execute(
        "INSERT OR IGNORE INTO bindings(origin,native,source) VALUES (?1,?2,?3)",
        params![client.server(), native, client.session_id()],
    )?;
    let source: String = transaction.query_row(
        "SELECT source FROM bindings WHERE origin=?1 AND native=?2",
        params![client.server(), native],
        |row| row.get(0),
    )?;
    ensure!(
        source == client.session_id(),
        "OpenCode native session already belongs to another Conversations session; reopen its original wrapped terminal"
    );
    transaction.commit()?;
    Ok(())
}

pub(crate) async fn resolve(
    server: &str,
    cookie: Option<&str>,
    native: &str,
) -> Result<MessagingClient> {
    native_id(native)?;
    let canonical = MessagingClient::new(server, "context-validation")?;
    let origin = canonical.server().to_owned();
    let db = registry()?;
    let source: Option<String> = db
        .query_row(
            "SELECT source FROM bindings WHERE origin=?1 AND native=?2",
            params![&origin, native],
            |row| row.get(0),
        )
        .optional()?;
    let source = match source {
        Some(source) => source,
        None => {
            let other = other_origins_for_native(&db, native, &origin)?;
            anyhow::bail!(missing_binding_message(&origin, native, &other));
        }
    };
    let client = match cookie {
        Some(cookie) => MessagingClient::with_cookie(server, &source, Some(cookie.to_owned()))?,
        None => MessagingClient::new(server, &source)?,
    };
    ensure!(
        client.native_session_id().await? == native,
        "Conversations source now belongs to a different native session"
    );
    // Metadata can be visible through a read share. Each tool's existing server
    // operation, not this lookup, enforces ownership and communication permissions.
    Ok(client)
}

fn other_origins_for_native(
    db: &Connection,
    native: &str,
    configured: &str,
) -> Result<Vec<String>> {
    let mut statement = db.prepare(
        "SELECT DISTINCT origin FROM bindings WHERE native=?1 AND origin<>?2 ORDER BY origin",
    )?;
    let rows = statement.query_map(params![native, configured], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Explain what is missing so the user can act. The common shared-server
/// failure — the MCP server is pointed at one Conversations deployment while
/// the session's wrapped terminal registered its binding under another — is
/// named explicitly so the user does not retrace install steps that are
/// already correct.
pub(crate) fn missing_binding_message(
    origin: &str,
    native: &str,
    other_origins: &[String],
) -> String {
    match other_origins {
        [] => format!(
            "No Conversations binding for OpenCode native session {native} at {origin}. \
             Bindings are written by the personal OpenCode delivery plugin (install with \
             `conversations mcp install --agent opencode`) running in a TUI that was launched \
             inside a Conversations-wrapped terminal (`conversations host wrap …` or an \
             adk/cmux-managed terminal) and attached to this exact session. A server-side \
             OpenCode session (e.g. created against `opencode serve --service` without ever \
             opening its TUI in a wrapped terminal) has no binding. Reopen this session in \
             its wrapped terminal, or start a fresh handoff from a session that has one."
        ),
        [bound] => format!(
            "OpenCode native session {native} is bound to a Conversations session at \
             {bound}, but this MCP server is configured for {origin}. Point the \
             Conversations MCP server in your OpenCode configuration at {bound} (the \
             `--server` argument of `conversations mcp serve --session-context opencode`), \
             then restart the agent's MCP server. If your OpenCode session is wrapped \
             under {origin} instead, rebind it there by reopening it in a Conversations \
             terminal configured for {origin}."
        ),
        _ => {
            let joined = other_origins.join(", ");
            format!(
                "OpenCode native session {native} is bound to Conversations sessions at \
                 {joined}, but this MCP server is configured for {origin}. Point the \
                 Conversations MCP server in your OpenCode configuration at the deployment \
                 this session's host uses (the `--server` argument of \
                 `conversations mcp serve --session-context opencode`), then restart the \
                 agent's MCP server."
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binding_message_when_nothing_bound_tells_the_user_how_to_bind_it() {
        let message = missing_binding_message(
            "https://conversations.arrakis.dev/",
            "ses_e9ff51431ffepwnqljwwt6eEQ4",
            &[],
        );
        // Operator and agent need both the identifier they looked up and the
        // Conversations origin they looked it up under, to tell which install
        // (or server) is missing the binding.
        assert!(message.contains("ses_e9ff51431ffepwnqljwwt6eEQ4"));
        assert!(message.contains("https://conversations.arrakis.dev/"));
        // The exact command that creates the plugin, so they do not have to
        // guess "install the plugin how?".
        assert!(message.contains("conversations mcp install --agent opencode"));
        // The shared-server failure mode where the TUI was never opened in a
        // wrapped terminal; naming it stops users retracing install steps that
        // are already correct.
        assert!(message.contains("opencode serve --service"));
        assert!(message.contains("wrapped terminal"));
    }

    #[test]
    fn missing_binding_message_when_bound_under_one_other_origin_points_at_that_origin() {
        // The failing case the reviewer caught: a user who runs `conversations
        // mcp bridge --native-session` against conversations.kubemaster.com in
        // their wrapped terminal, while OpenCode's MCP server is still
        // configured to talk to conversations.arrakis.dev. Without the change
        // the error does not name conversations.kubemaster.com at all, so the
        // user retraces install steps instead of fixing the `--server` argument.
        let message = missing_binding_message(
            "https://conversations.arrakis.dev/",
            "ses_e9ff51431ffepwnqljwwt6eEQ4",
            &["https://conversations.kubemaster.com/".into()],
        );
        assert!(message.contains("ses_e9ff51431ffepwnqljwwt6eEQ4"));
        assert!(message.contains("https://conversations.arrakis.dev/"));
        assert!(message.contains("https://conversations.kubemaster.com/"));
        // The fix is a configuration change to the agent's MCP server, not a
        // re-install, so the message names the exact argument and the restart.
        assert!(message.contains("--server"));
        assert!(message.contains("mcp serve --session-context opencode"));
        assert!(message.contains("restart"));
        // When there is a concrete other origin, the generic "server-side
        // session" hint would mislead the user; we drop it.
        assert!(!message.contains("opencode serve --service"));
    }

    #[test]
    fn missing_binding_message_when_bound_under_two_other_origins_lists_both() {
        // Users who switch between a staging and a production deployment can
        // end up with the same native id bound under both, while the MCP
        // server is pointed at a third (loopback test or another deployment).
        // Without the change the message mentions no other origin at all.
        let message = missing_binding_message(
            "http://127.0.0.1:57287/",
            "ses_e9ff51431ffepwnqljwwt6eEQ4",
            &[
                "https://conversations.arrakis.dev/".into(),
                "https://conversations.kubemaster.com/".into(),
            ],
        );
        assert!(message.contains("https://conversations.arrakis.dev/"));
        assert!(message.contains("https://conversations.kubemaster.com/"));
        assert!(message.contains("http://127.0.0.1:57287/"));
        // The user picks the right deployment themselves; we do not guess.
        assert!(message.contains("the deployment this session's host uses"));
        assert!(message.contains("--server"));
    }

    #[test]
    fn native_id_rejects_shapes_the_resolver_cannot_accept() {
        assert!(native_id("ses_abc").is_ok());
        assert!(native_id("ses_").is_err());
        assert!(native_id("").is_err());
        assert!(native_id("other_abc").is_err());
        assert!(native_id("ses_abc spaces").is_err());
    }
}
