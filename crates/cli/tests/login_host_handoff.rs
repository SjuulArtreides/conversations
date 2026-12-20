#![cfg(unix)]
//! `conversations login` hands off to host mode: the real binary logs in to
//! the real server router on loopback, in an isolated user.
//!
//! What must hold: every successful login names a pasteable command that
//! starts host mode on the same, explicit server through this exact binary
//! (PATH need not contain it). Without a terminal the login output is only
//! that and nothing is asked. On a terminal it offers to start host mode,
//! defaulting to No; accepting runs the foreground host on the same server
//! with the saved login.

#[path = "support/owned_process.rs"]
#[allow(dead_code)]
mod owned_process;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use conversations_server::auth::{oidc, OidcClient};
use conversations_server::{build_router_with_oidc_client, AppState, Config, SqliteRepo};
use portable_pty::{CommandBuilder, PtySize};
use serde_json::json;

const BIN: &str = env!("CARGO_BIN_EXE_conversations");
const ALICE: &str = "alice@example.com";
const PASSWORD: &str = "test-password-123";
const START_PROMPT: &str = "Start host mode now?";

/// The real server router on loopback with auth on and Alice registered.
struct Central {
    _runtime: tokio::runtime::Runtime,
    url: String,
}

impl Central {
    fn start(dir: &Path) -> Self {
        let central = Self::serve(dir, Config::default());
        let response = reqwest::blocking::Client::new()
            .post(format!("{}/auth/register", central.url))
            .json(&json!({"email": ALICE, "password": PASSWORD, "display_name": "Alice"}))
            .send()
            .unwrap();
        assert_eq!(response.status(), 201);
        central
    }

    /// The same router with Google sign-in configured and nobody registered.
    /// Its OIDC client comes from a static discovery document, so nothing
    /// reaches Google.
    fn start_with_google(dir: &Path) -> Self {
        Self::serve(
            dir,
            Config {
                google_client_id: Some("test-client".into()),
                google_client_secret: Some("test-client-secret".into()),
                oidc_redirect_url: Some("https://conversations.invalid/auth/callback".into()),
                ..Config::default()
            },
        )
    }

    fn serve(dir: &Path, config: Config) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let database = format!("sqlite://{}?mode=rwc", dir.join("central.sqlite").display());
        let url = runtime.block_on(async {
            let repo = SqliteRepo::connect(&database).await.unwrap();
            let config = Config {
                auth_enabled: true,
                password_auth_enabled: true,
                cookie_secure: false,
                ..config
            };
            let client = config.google_configured().then(|| {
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
                    oidc::google_client_from_metadata(&config, metadata).unwrap(),
                ))
            });
            let state = AppState::new(Arc::new(repo), Arc::new(config));
            let app = build_router_with_oidc_client(state, client).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            url
        });
        Self {
            _runtime: runtime,
            url,
        }
    }
}

struct Env {
    root: tempfile::TempDir,
    central: Central,
}

impl Env {
    fn new() -> Self {
        Self::with_central(Central::start)
    }

    fn with_central(start: fn(&Path) -> Central) -> Self {
        let root = tempfile::tempdir().unwrap();
        let central = start(root.path());
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        Self { root, central }
    }

    fn runtime(&self) -> PathBuf {
        self.root.path().join("runtime")
    }

    /// A clean user environment whose PATH cannot find `conversations`.
    fn environment(&self) -> Vec<(&'static str, PathBuf)> {
        let home = self.root.path().join("home");
        vec![
            ("XDG_CONFIG_HOME", home.join(".config")),
            ("HOME", home),
            ("PATH", "/usr/bin:/bin".into()),
            ("TERM", "xterm-256color".into()),
            ("CONVERSATIONS_HOST_DIR", self.runtime()),
        ]
    }

    fn login_args(&self) -> [&str; 7] {
        [
            "--server",
            &self.central.url,
            "login",
            "--email",
            ALICE,
            "--password",
            PASSWORD,
        ]
    }

    /// The handoff command `login` must print for this server.
    fn expected_command(&self) -> String {
        let exe = std::fs::canonicalize(BIN).unwrap();
        format!("'{}' --server '{}' host", exe.display(), self.central.url)
    }

    fn terminal(&self) -> Terminal {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new(BIN);
        command.env_clear();
        for (key, value) in self.environment() {
            command.env(key, value);
        }
        command.cwd(self.root.path());
        command.args(self.login_args());
        let child = pty.slave.spawn_command(command).unwrap();
        drop(pty.slave);
        let mut reader = pty.master.try_clone_reader().unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = output.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Terminal {
            output,
            writer: pty.master.take_writer().unwrap(),
            _master: pty.master,
            child,
        }
    }
}

/// `login` under a real terminal; it leads its own session and process group.
struct Terminal {
    output: Arc<Mutex<Vec<u8>>>,
    writer: Box<dyn Write + Send>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

impl Terminal {
    fn screen(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for_text(&self, text: &str) {
        self.wait_for(text, |terminal| terminal.screen().contains(text));
    }

    fn press(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).unwrap();
        self.writer.flush().unwrap();
    }

    fn exit_status(&mut self) -> portable_pty::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "login did not exit; screen:\n{}",
                self.screen()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Decline making this server the default, then wait for the host offer.
    fn reach_host_offer(&mut self) {
        self.wait_for_text("as your default server?");
        self.press("n");
        self.wait_for_text(START_PROMPT);
    }
}

impl Drop for Terminal {
    /// While `login` is unreaped its group id cannot be reused, so only a
    /// still-running group is signalled.
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            if let Some(pid) = self.child.process_id() {
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
            }
            let _ = self.child.wait();
        }
    }
}

#[test]
fn noninteractive_login_prints_a_pasteable_host_command_and_asks_nothing() {
    let env = Env::new();
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .envs(env.environment())
        .args(env.login_args());
    let output = owned_process::run(&mut command, b"", Duration::from_secs(30)).unwrap();
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert!(output.status.success(), "{output:?}");
    let url = &env.central.url;
    assert_eq!(
        stdout,
        format!(
            "Logged in as Alice on {url}.\nTo start host mode on {url}, run:\n  {}\n",
            env.expected_command()
        )
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains(START_PROMPT),
        "{output:?}"
    );
    assert!(!env.runtime().exists(), "no host may start");

    // The printed line runs as-is from a shell whose PATH lacks the binary.
    let line = stdout.lines().last().unwrap().trim();
    let mut pasted = Command::new("/bin/sh");
    pasted
        .env_clear()
        .envs(env.environment())
        .arg("-c")
        .arg(format!("{line} --help"));
    let help = owned_process::run(&mut pasted, b"", Duration::from_secs(30)).unwrap();
    assert!(help.status.success(), "{help:?}");
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("Usage: conversations host"),
        "{help:?}"
    );
}

/// A server with Google sign-in refuses `--register`; the CLI must pass on the
/// server's instructions and save no login.
#[test]
fn register_on_a_google_server_prints_the_servers_instructions() {
    let env = Env::with_central(Central::start_with_google);
    let mut command = Command::new(BIN);
    command.env_clear().envs(env.environment()).args([
        "--server",
        &env.central.url,
        "login",
        "--register",
        "--email",
        ALICE,
        "--password",
        PASSWORD,
    ]);
    let output = owned_process::run(&mut command, b"", Duration::from_secs(30)).unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "registration failed: this server creates accounts through Google sign-in: \
             sign in with Google in the browser, then set a password under Settings"
        ),
        "{output:?}"
    );

    // No login was saved.
    let mut logout = Command::new(BIN);
    logout
        .env_clear()
        .envs(env.environment())
        .args(["--server", &env.central.url, "logout"]);
    let output = owned_process::run(&mut logout, b"", Duration::from_secs(30)).unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("No saved session"),
        "{output:?}"
    );
}

#[test]
fn interactive_login_offers_host_mode_and_defaults_to_no() {
    let env = Env::new();
    let mut terminal = env.terminal();
    terminal.reach_host_offer();
    assert!(terminal.screen().contains(&env.expected_command()));
    terminal.press("\r");
    assert!(terminal.exit_status().success(), "{}", terminal.screen());
    assert!(!env.runtime().exists(), "declining must not start a host");
}

#[test]
fn accepting_the_offer_runs_the_foreground_host_with_the_saved_login() {
    let env = Env::new();
    let mut terminal = env.terminal();
    terminal.reach_host_offer();
    terminal.press("y");
    let socket = env.runtime().join("host.sock");
    terminal.wait_for("the host socket", |_| socket.exists());
    terminal.wait_for_text(&format!("host → {}", env.central.url));
    terminal.wait_for_text("browser approval prompt");
    let screen = terminal.screen();
    assert!(
        !screen.contains("No localhost login"),
        "the host must use the saved login:\n{screen}"
    );
    terminal.wait_for_text("No browser is approved for this host yet");
    terminal.press("\r");
    terminal.wait_for_text("The host keeps running");
    // Foreground: login has become the host and keeps running.
    assert!(terminal.child.try_wait().unwrap().is_none(), "{screen}");
}

#[test]
fn first_login_can_approve_a_pasted_browser_key_after_confirmation() {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    use base64::Engine;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let public_key = key.public_key().as_ref();
    let fingerprint =
        URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, public_key));

    let env = Env::new();
    let mut terminal = env.terminal();
    terminal.reach_host_offer();
    terminal.press("y");
    terminal.wait_for_text("Skip for now");
    // The test server uses HTTP, so the two choices are paste and skip.
    terminal.press("\x1b[A\r");
    terminal.wait_for_text("Paste the browser public key");
    terminal.press(&format!("{}\r", STANDARD.encode(public_key)));
    terminal.wait_for_text(&fingerprint);

    let conn = rusqlite::Connection::open(env.runtime().join("authz.db")).unwrap();
    let approved = || {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM credentials WHERE cred_id=?1 AND kind='owner')",
            [&fingerprint],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    };
    assert!(!approved(), "a pasted key requires explicit approval");
    terminal.wait_for_text("Approve it as an owner");
    terminal.press("y");
    terminal.wait_for_text("Approved browser");
    assert!(approved());
}
