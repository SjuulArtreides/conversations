//! Guided browser approval at host startup.
//!
//! After the machine pairing prompt runs, an interactive host also walks the
//! owner through browser keys the saved login's account published that have
//! not been approved here and were not permanently refused here. For every
//! candidate the owner compares the fingerprint printed here with the one that
//! browser shows (identical form, the full `kid`), then answers approve / not
//! now / refuse. A refusal may be made permanent; the record is bound to the
//! exact credential id, so a new key under the same label is offered again.
//! Approving from any surface (this prompt, the local page) clears a matching
//! refusal, so the owner can always recover from a permanent refusal by
//! approving the key again.
//!
//! The server and the account only suggest candidates. Everything that reaches
//! the prompt from the server (label, created_at, kid) is treated as display
//! data: labels are stripped of control characters and bounded, the
//! fingerprint shown is recomputed locally from the public key that will be
//! approved, and only the exact public key whose fingerprint was shown is
//! enrolled. A compromised server cannot forge a prompt or swap the key
//! between display and approval.
//!
//! Headless hosts (no stdin TTY, wrapped, scripted) never prompt. They print
//! one hint line per candidate pointing at the local management page (or a
//! paired machine), which is the same existing path the local approval UI
//! uses.
//!
//! Serialized with the machine pairing prompt through the shared process
//! terminal lock in `machine_pairing`: machine prompts first, then browser
//! prompts, never overlapping the browser-onboarding dialoguer prompt or the
//! shell handed to `host ... shell -- …`.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use conversations_core::private_channel::AccessCredential;

use super::authz::{
    self,
    envelope::{key_id, valid_key_id, Alg},
    store::{machine_label, now_secs, Store},
};
use super::machine_pairing;

/// Opt-out for scripted terminals that must never see a prompt. Separate from
/// the machine prompt opt-out so an owner can keep the machine prompt and
/// disable only the browser one if they want (or vice versa).
const OPT_OUT: &str = "CONVERSATIONS_NO_STARTUP_BROWSER_APPROVAL";

/// Owner permissions a prompt-approved browser receives. Matches the Approve
/// button in the local Host access page (`LocalHostTrust.tsx`, `permissions`):
/// the brief requires the prompt and the button give exactly the same access,
/// through the same `enroll_from_cli` path.
pub(super) const PROMPT_BROWSER_GRANTS: &[&str] = &[
    "history.read",
    "session.write",
    "session.start",
    "session.reopen",
    "session.pr_comment",
    "session.manage_sharing",
    "host.settings_read",
    "host.settings_write",
    "passkey.manage",
    "browser_trust.manage",
];

/// Default label applied to a candidate whose server-supplied label is empty
/// after sanitising. Kept short and human-readable so the prompt is still
/// usable when the server sends `""`.
const EMPTY_LABEL_FALLBACK: &str = "Browser (no label)";

/// Same rule the machine pairing prompt uses: only fire for a foreground host
/// on a real terminal, never under cmux's non-prompting opt-out envs, never
/// when a sibling prompt already said no via `CI` or `CONVERSATIONS_WRAPPED`.
pub(super) fn interactive(
    stdin_tty: bool,
    stderr_tty: bool,
    env: impl Fn(&str) -> Option<String>,
) -> bool {
    stdin_tty
        && stderr_tty
        && [
            "CONVERSATIONS_WRAPPED",
            OPT_OUT,
            super::onboarding::opt_out_env(),
            "CI",
        ]
        .iter()
        .all(|name| env(name).is_none_or(|value| value.is_empty()))
}

/// One browser key the startup prompt may offer to approve here. Built from a
/// server directory entry after verifying that the server-supplied kid matches
/// the fingerprint we compute from the server-supplied public key; the label
/// is bounded and stripped of control characters before storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Candidate {
    /// Fingerprint recomputed locally from `public_key`. Equal to the server's
    /// kid field, because `candidate_from_directory` rejects any entry where
    /// they differ.
    pub kid: String,
    /// The browser's ES256 public key, as standard base64. The exact value
    /// enrolled when the owner approves this candidate.
    pub public_key_b64: String,
    /// Decoded public key bytes, kept alongside the base64 form so the test
    /// harness can assert what is approved without round-tripping base64.
    pub public_key: Vec<u8>,
    /// Owner-facing label, sanitised: control characters and terminal escape
    /// sequences stripped, length bounded by `machine_label`.
    pub label: String,
    /// Owner-facing publish time as the server reported it, likewise sanitised.
    /// Empty if the server sent nothing usable.
    pub created_at: String,
}

/// One entry from `/api/user-keys` for the owner's account. The shape mirrors
/// `web::DirectoryKey` on purpose so the prompt and the local page agree on
/// the source of truth.
#[derive(Debug, Clone)]
pub(super) struct DirectoryKey {
    pub kid: String,
    pub alg: String,
    pub public_key_b64: String,
    pub label: String,
    pub created_at: String,
}

/// Convert a server directory entry into a `Candidate` the prompt may show.
///
/// Returns `None` when the entry cannot be safely approved: non-ES256 key,
/// malformed base64, the kid the server sent does not match the fingerprint
/// of the public key it sent (so a compromised server cannot show one
/// fingerprint and enrol another), or the public key has the wrong shape.
pub(super) fn candidate_from_directory(entry: &DirectoryKey) -> Option<Candidate> {
    if entry.alg != "es256" {
        return None;
    }
    let public_key = STANDARD.decode(entry.public_key_b64.trim()).ok()?;
    if !Alg::Es256.valid_public_key(&public_key) {
        return None;
    }
    let local_kid = key_id(&public_key);
    if !valid_key_id(&entry.kid) || local_kid != entry.kid {
        return None;
    }
    let cleaned_label = machine_label(&entry.label);
    let label = if cleaned_label == "Unnamed machine" {
        EMPTY_LABEL_FALLBACK.to_owned()
    } else {
        cleaned_label
    };
    let created_at: String = conversations_core::host_relay::clean_text(entry.created_at.trim())
        .chars()
        .take(64)
        .collect();
    Some(Candidate {
        kid: local_kid,
        public_key_b64: STANDARD.encode(&public_key),
        public_key,
        label,
        created_at,
    })
}

/// Pick the keys to offer: directory entries whose kid we verified, that are
/// not already enrolled here, and were not permanently refused here.
pub(super) fn candidates(
    directory: &[DirectoryKey],
    credentials: &[AccessCredential],
    refused_kids: &[String],
) -> Vec<Candidate> {
    let approved: std::collections::HashSet<&str> = credentials
        .iter()
        .filter(|c| !c.revoked)
        .map(|c| c.kid.as_str())
        .collect();
    let refused: std::collections::HashSet<&str> =
        refused_kids.iter().map(String::as_str).collect();
    let mut out = Vec::with_capacity(directory.len());
    let mut seen = std::collections::HashSet::new();
    for entry in directory {
        let Some(candidate) = candidate_from_directory(entry) else {
            continue;
        };
        if approved.contains(candidate.kid.as_str()) {
            continue;
        }
        if refused.contains(candidate.kid.as_str()) {
            continue;
        }
        if !seen.insert(candidate.kid.clone()) {
            continue;
        }
        out.push(candidate);
    }
    out
}

/// What the owner picked for one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Approve,
    NotNow,
    Refuse,
    RefusePermanently,
}

/// The question text, kept pure so tests can assert the wording. Shows the
/// full fingerprint in the same form the browser's "Publish my fingerprint"
/// panel shows it (`key.kid`, 43 url-safe base64 chars).
pub(super) fn candidate_question(candidate: &Candidate) -> String {
    let mut question = String::new();
    question.push_str("\nA browser signed in on your account is waiting for approval:\n");
    question.push_str(&format!("  Label:    {}\n", candidate.label));
    if !candidate.created_at.is_empty() {
        question.push_str(&format!("  Published: {}\n", candidate.created_at));
    }
    question.push_str(&format!("  Fingerprint (full): {}\n", candidate.kid));
    question.push_str(
        "  Compare this exact string with the fingerprint that browser shows under \"Publish my fingerprint\" or Settings → Host access.\n",
    );
    question.push_str("[a] approve here  [n] not now  [r] refuse\n> ");
    question
}

/// The follow-up question after `r`.
pub(super) fn refuse_permanent_question(candidate: &Candidate) -> String {
    format!(
        "Refuse {} permanently? (y = never offer this exact key again; approving later undoes this; N = ask again at next startup)\n> ",
        candidate.label
    )
}

/// Read one answer for `candidate` from `reader`. Default on plain Enter or
/// EOF is `NotNow`; nothing is ever approved without an explicit yes.
pub(super) fn read_answer<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    candidate: &Candidate,
) -> Result<Answer> {
    write!(writer, "{}", candidate_question(candidate))?;
    writer.flush()?;
    let mut line = String::new();
    let read = reader.read_line(&mut line)?;
    if read == 0 {
        return Ok(Answer::NotNow);
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "a" | "approve" | "y" | "yes" => Ok(Answer::Approve),
        "r" | "refuse" | "no" | "deny" => {
            write!(writer, "{}", refuse_permanent_question(candidate))?;
            writer.flush()?;
            let mut follow = String::new();
            let read = reader.read_line(&mut follow)?;
            if read == 0 {
                return Ok(Answer::Refuse);
            }
            match follow.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => Ok(Answer::RefusePermanently),
                _ => Ok(Answer::Refuse),
            }
        }
        _ => Ok(Answer::NotNow),
    }
}

/// What a dry-run of the prompt did for one candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Decision {
    Approve,
    NotNow,
    Refuse { permanent: bool },
}

impl From<Answer> for Decision {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Approve => Decision::Approve,
            Answer::NotNow => Decision::NotNow,
            Answer::Refuse => Decision::Refuse { permanent: false },
            Answer::RefusePermanently => Decision::Refuse { permanent: true },
        }
    }
}

/// Side effects a prompt execution performs: shared by tests and the live
/// startup path so the prompt loop and the audit it leaves behind are the
/// same in both.
pub(super) trait PromptSink {
    /// Enrol `candidate` as an owner browser credential on this host with the
    /// full `PROMPT_BROWSER_GRANTS` set and clear any matching refusal.
    fn approve(&mut self, candidate: &Candidate) -> Result<String>;
    fn refuse_permanent(&mut self, candidate: &Candidate) -> Result<()>;
}

/// Run the prompt loop against `candidates` with `reader`/`writer` and `sink`.
pub(super) fn drive<R: BufRead, W: Write, S: PromptSink>(
    reader: &mut R,
    writer: &mut W,
    candidates: &[Candidate],
    sink: &mut S,
) -> Result<Vec<Decision>> {
    let mut decisions = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let answer = read_answer(reader, writer, candidate)?;
        match answer {
            Answer::Approve => {
                let credential = sink.approve(candidate)?;
                writeln!(
                    writer,
                    "Approved {}: it now has full access to this host. Credential: {credential}",
                    candidate.label
                )?;
            }
            Answer::NotNow => {
                writeln!(
                    writer,
                    "Not approved. {} will be offered again at the next startup.",
                    candidate.label
                )?;
            }
            Answer::Refuse => {
                writeln!(
                    writer,
                    "Refused for this startup only. {} will be offered again at the next startup.",
                    candidate.label
                )?;
            }
            Answer::RefusePermanently => {
                sink.refuse_permanent(candidate)?;
                writeln!(
                    writer,
                    "Refused permanently. {} will not be offered again until you approve it (either here or from the local Host access page).",
                    candidate.label,
                )?;
            }
        }
        decisions.push(Decision::from(answer));
    }
    Ok(decisions)
}

/// Writes the headless hint block used when the host cannot prompt. Points at
/// the surface that already exists (the local management page), rather than
/// adding a new CLI command just so we have something to say.
pub(super) fn write_headless_block<W: Write>(
    writer: &mut W,
    port: Option<u16>,
    candidates: &[Candidate],
) -> std::io::Result<()> {
    if candidates.is_empty() {
        return Ok(());
    }
    writeln!(writer)?;
    writeln!(
        writer,
        "No terminal: skipping the browser approval prompt. {} browser key(s) waiting:",
        candidates.len()
    )?;
    for candidate in candidates {
        writeln!(writer, "  {}  {}", candidate.kid, candidate.label)?;
    }
    let where_to = match port {
        Some(port) => {
            format!("open http://localhost:{port}/settings and use \"Waiting for approval\"")
        }
        None => "open the local Host access page on this machine".to_owned(),
    };
    writeln!(
        writer,
        "  Approve each one on this machine ({where_to}), or from a machine already paired with this one."
    )?;
    Ok(())
}

/// Snapshot of what the prompt sees at startup; built with a short-lived
/// network call so the prompt loop itself is deterministic in tests.
pub(super) struct Snapshot {
    pub candidates: Vec<Candidate>,
}

/// The startup error that is printed, not fatal: the host keeps running.
pub(super) fn describe_listing_error(error: &anyhow::Error) -> String {
    format!(
        "Cannot list browser keys waiting for approval right now: {error:#}. The host keeps running; approve from the local Host access page instead."
    )
}

/// Fetch /api/me + /api/user-keys and build the candidate list. Mirrors
/// `web::waiting_keys` so the prompt and the local page share the same source.
async fn fetch_snapshot(server: &str, dir: &Path) -> Result<Snapshot> {
    let cookie = crate::credentials::cookie_for(server).context("no saved server login")?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    #[derive(serde::Deserialize)]
    struct Me {
        email: String,
    }
    #[derive(serde::Deserialize)]
    struct Directory {
        users: Vec<DirectoryUser>,
    }
    #[derive(serde::Deserialize)]
    struct DirectoryUser {
        email: String,
        keys: Vec<WireKey>,
    }
    #[derive(serde::Deserialize)]
    struct WireKey {
        kid: String,
        alg: String,
        public_key: String,
        label: String,
        created_at: String,
    }
    let base = server.trim_end_matches('/');
    let me: Me = client
        .get(format!("{base}/api/me"))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut url = reqwest::Url::parse(&format!("{base}/api/user-keys"))?;
    url.query_pairs_mut()
        .append_pair("q", &me.email)
        .append_pair("limit", "20");
    let directory: Directory = client
        .get(url)
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let entries: Vec<DirectoryKey> = directory
        .users
        .into_iter()
        .filter(|u| u.email == me.email)
        .flat_map(|u| u.keys)
        .map(|k| DirectoryKey {
            kid: k.kid,
            alg: k.alg,
            public_key_b64: k.public_key,
            label: k.label,
            created_at: k.created_at,
        })
        .collect();
    let (credentials, refused_kids) = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || -> Result<(Vec<AccessCredential>, Vec<String>)> {
            authz::ensure_dir(&dir)?;
            let credentials = super::access_metadata::list(&dir)?;
            let store = Store::open(&dir)?;
            let refused: Vec<String> = store
                .refused_browser_keys()?
                .into_iter()
                .map(|r| r.kid)
                .collect();
            Ok((credentials, refused))
        })
        .await??
    };
    Ok(Snapshot {
        candidates: candidates(&entries, &credentials, &refused_kids),
    })
}

/// The live sink the startup thread uses to apply a decision. Enrols exactly
/// the public key whose fingerprint the owner just saw, through the same
/// `authz::enroll_from_cli` path the local page's Approve button uses, and
/// clears a matching refusal so approving via any surface is the recovery.
struct LiveSink {
    dir: PathBuf,
}

impl PromptSink for LiveSink {
    fn approve(&mut self, candidate: &Candidate) -> Result<String> {
        let grants: Vec<String> = PROMPT_BROWSER_GRANTS
            .iter()
            .map(|g| (*g).to_owned())
            .collect();
        let (kid, _) = authz::enroll_from_cli(
            &self.dir,
            "owner",
            "es256",
            &candidate.public_key_b64,
            &candidate.label,
            &grants,
        )?;
        anyhow::ensure!(
            kid == candidate.kid,
            "enrolled kid differs from the fingerprint shown: refusing"
        );
        let mut store = Store::open(&self.dir)?;
        let _ = store.clear_browser_key_refusal(&candidate.kid)?;
        Ok(kid)
    }

    fn refuse_permanent(&mut self, candidate: &Candidate) -> Result<()> {
        authz::ensure_dir(&self.dir)?;
        let mut store = Store::open(&self.dir)?;
        store.refuse_browser_key(&candidate.kid, &candidate.label, now_secs())?;
        Ok(())
    }
}

/// Offer the startup browser approval prompt on a detached thread when this
/// start is interactive. Returns at once so the daemon keeps serving while
/// the owner answers; the caller keeps the returned guard so the terminal is
/// restored on shutdown even if a prompt was still open.
pub(super) fn offer(
    dir: &Path,
    server: &str,
    web_port: Option<u16>,
) -> Option<super::onboarding::TerminalRestore> {
    let env = |name: &str| std::env::var(name).ok();
    let stdin_tty =
        std::io::IsTerminal::is_terminal(&std::io::stdin()) && super::onboarding::foreground();
    let stderr_tty = std::io::IsTerminal::is_terminal(&std::io::stderr());
    if !interactive(stdin_tty, stderr_tty, env) {
        let (dir, server) = (dir.to_path_buf(), server.to_owned());
        std::thread::Builder::new()
            .name("browser-approval-hint".into())
            .spawn(move || run_headless(&dir, &server, web_port))
            .ok()?;
        return None;
    }
    let restore = super::onboarding::capture_terminal()?;
    let (dir, server) = (dir.to_path_buf(), server.to_owned());
    std::thread::Builder::new()
        .name("browser-approval".into())
        .spawn(move || {
            // Serialize with the sibling machine pairing prompt and the
            // browser-onboarding dialoguer prompt. Machine prompts first:
            // the machine thread takes the lock before this one gets a chance
            // to, because `offer()` for machine pairing is called first in
            // the daemon, and both use the same process mutex.
            let _guard = machine_pairing::terminal_lock()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Err(error) = run_interactive(&dir, &server) {
                eprintln!(
                    "Browser approval prompt stopped: {error:#}. The host keeps running; approve later from the local Host access page."
                );
            }
        })
        .ok()?;
    Some(restore)
}

fn run_headless(dir: &Path, server: &str, web_port: Option<u16>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Browser approval hint skipped: {error:#}. The host keeps running.");
            return;
        }
    };
    let snapshot = match runtime.block_on(fetch_snapshot(server, dir)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("{}", describe_listing_error(&error));
            return;
        }
    };
    let mut stderr = std::io::stderr().lock();
    let _ = write_headless_block(&mut stderr, web_port, &snapshot.candidates);
}

fn run_interactive(dir: &Path, server: &str) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let snapshot = match runtime.block_on(fetch_snapshot(server, dir)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("{}", describe_listing_error(&error));
            return Ok(());
        }
    };
    if snapshot.candidates.is_empty() {
        return Ok(());
    }
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut stderr = std::io::stderr().lock();
    let mut sink = LiveSink {
        dir: dir.to_path_buf(),
    };
    drive(&mut reader, &mut stderr, &snapshot.candidates, &mut sink)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use conversations_core::private_channel::AccessCredential;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    fn fresh_es256_key() -> (Vec<u8>, String) {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = pair.public_key().as_ref().to_vec();
        let kid = key_id(&public);
        (public, kid)
    }

    fn directory_entry(label: &str) -> (DirectoryKey, Vec<u8>, String) {
        let (public, kid) = fresh_es256_key();
        let entry = DirectoryKey {
            kid: kid.clone(),
            alg: "es256".into(),
            public_key_b64: STANDARD.encode(&public),
            label: label.into(),
            created_at: "2026-11-29T12:00:00Z".into(),
        };
        (entry, public, kid)
    }

    #[test]
    fn interactive_matches_sibling_prompt_rules() {
        assert!(interactive(true, true, env(&[])));
        assert!(!interactive(false, true, env(&[])));
        assert!(!interactive(true, false, env(&[])));
        for name in [
            "CONVERSATIONS_WRAPPED",
            OPT_OUT,
            "CI",
            super::super::onboarding::opt_out_env(),
        ] {
            let vars: &'static [(&'static str, &'static str)] =
                Box::leak(vec![(name, "1")].into_boxed_slice());
            assert!(!interactive(true, true, env(vars)), "{name}");
        }
    }

    #[test]
    fn cmux_shell_with_host_control_still_prompts() {
        // The browser prompt must honour the same rule as the machine one:
        // `CONVERSATIONS_HOST_CONTROL` is NOT a reason to fall back, because
        // in that shape the daemon owns stdin while the shell handed to
        // `host ... shell -- …` runs only after the daemon returns.
        let vars: &'static [(&'static str, &'static str)] =
            Box::leak(vec![("CONVERSATIONS_HOST_CONTROL", "1")].into_boxed_slice());
        assert!(interactive(true, true, env(vars)));
    }

    #[test]
    fn candidate_rejects_non_es256_entry() {
        let (_public, kid) = fresh_es256_key();
        let bad = DirectoryKey {
            kid,
            alg: "ed25519".into(),
            public_key_b64: STANDARD.encode([0u8; 32]),
            label: "X".into(),
            created_at: String::new(),
        };
        assert!(candidate_from_directory(&bad).is_none());
    }

    #[test]
    fn candidate_rejects_kid_that_does_not_match_public_key() {
        // Server tries to display one fingerprint but enrol a different key.
        let (public_a, _kid_a) = fresh_es256_key();
        let (_public_b, kid_b) = fresh_es256_key();
        let entry = DirectoryKey {
            kid: kid_b,
            alg: "es256".into(),
            public_key_b64: STANDARD.encode(&public_a),
            label: "Mismatched".into(),
            created_at: String::new(),
        };
        assert!(candidate_from_directory(&entry).is_none());
    }

    #[test]
    fn candidate_rejects_malformed_public_key_bytes() {
        let kid = B64.encode([0u8; 32]);
        let entry = DirectoryKey {
            kid,
            alg: "es256".into(),
            public_key_b64: "not-base64!".into(),
            label: "Broken".into(),
            created_at: String::new(),
        };
        assert!(candidate_from_directory(&entry).is_none());
    }

    #[test]
    fn candidate_label_strips_control_characters_and_bounds_length() {
        let (public, kid) = fresh_es256_key();
        // A label with an ANSI reset + a newline + overlong tail.
        let label = format!("\x1b[0mLaptop\x07\nCorrupted\nextra-{}", "x".repeat(200));
        let entry = DirectoryKey {
            kid,
            alg: "es256".into(),
            public_key_b64: STANDARD.encode(&public),
            label,
            created_at: "evil\x1b[31mred".into(),
        };
        let candidate = candidate_from_directory(&entry).unwrap();
        assert!(!candidate.label.contains('\x1b'), "{}", candidate.label);
        assert!(!candidate.label.contains('\n'), "{}", candidate.label);
        assert!(!candidate.label.contains('\x07'), "{}", candidate.label);
        assert!(candidate.label.chars().count() <= 64);
        assert!(!candidate.created_at.contains('\x1b'));
        // The computed fingerprint, not any server-supplied string, is what
        // the prompt will show and what the sink enrols.
        assert_eq!(candidate.kid, key_id(&candidate.public_key));
    }

    #[test]
    fn candidates_skip_approved_and_refused_entries() {
        let (approved, _public, approved_kid) = directory_entry("Already approved");
        let (fresh, _public_fresh, fresh_kid) = directory_entry("Fresh");
        let (refused, _public_refused, refused_kid) = directory_entry("Refused earlier");
        let credentials = vec![AccessCredential {
            kid: approved_kid.clone(),
            label: "already".into(),
            alg: "es256".into(),
            kind: "owner".into(),
            revoked: false,
            grants: Vec::new(),
        }];
        let refused_kids = vec![refused_kid.clone()];
        let picked = candidates(&[approved, fresh, refused], &credentials, &refused_kids);
        let kids: Vec<_> = picked.iter().map(|c| c.kid.clone()).collect();
        assert_eq!(kids, vec![fresh_kid]);
        assert!(!kids.contains(&approved_kid));
        assert!(!kids.contains(&refused_kid));
    }

    #[test]
    fn candidates_offer_a_key_whose_old_identity_was_refused() {
        // A fresh key under a previously-refused label must still appear.
        let (fresh, _public, _kid) = directory_entry("Laptop");
        let refused_kids = vec!["old-kid-does-not-match-anything-ever-xyz".to_owned()];
        let picked = candidates(std::slice::from_ref(&fresh), &[], &refused_kids);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].kid, fresh.kid);
    }

    #[test]
    fn candidates_skip_a_revoked_credential() {
        // A revoked credential must not count as approved: that key is
        // currently not trusted, so the prompt may re-offer it.
        let (fresh, _public, fresh_kid) = directory_entry("Laptop");
        let credentials = vec![AccessCredential {
            kid: fresh_kid.clone(),
            label: "old".into(),
            alg: "es256".into(),
            kind: "owner".into(),
            revoked: true,
            grants: Vec::new(),
        }];
        let picked = candidates(&[fresh], &credentials, &[]);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].kid, fresh_kid);
    }

    struct FakeSink {
        pub approved: Vec<(String, Vec<u8>)>,
        pub refused: Vec<String>,
    }

    impl PromptSink for FakeSink {
        fn approve(&mut self, candidate: &Candidate) -> Result<String> {
            self.approved
                .push((candidate.kid.clone(), candidate.public_key.clone()));
            Ok(format!("cred-{}", candidate.kid))
        }
        fn refuse_permanent(&mut self, candidate: &Candidate) -> Result<()> {
            self.refused.push(candidate.kid.clone());
            Ok(())
        }
    }

    fn drive_once(input: &[u8], candidate: Candidate) -> (Vec<Decision>, FakeSink, String) {
        let mut input = std::io::Cursor::new(input.to_vec());
        let mut writer = Vec::new();
        let mut sink = FakeSink {
            approved: Vec::new(),
            refused: Vec::new(),
        };
        let decisions = drive(&mut input, &mut writer, &[candidate], &mut sink).unwrap();
        (decisions, sink, String::from_utf8(writer).unwrap())
    }

    fn fake_candidate() -> (Candidate, Vec<u8>) {
        let (public, kid) = fresh_es256_key();
        (
            Candidate {
                kid,
                public_key_b64: STANDARD.encode(&public),
                public_key: public.clone(),
                label: "Pixel 7".into(),
                created_at: "2026-11-29T12:00:00Z".into(),
            },
            public,
        )
    }

    #[test]
    fn explicit_yes_approves_exactly_that_key() {
        let (candidate, public) = fake_candidate();
        let expected_kid = candidate.kid.clone();
        let (decisions, sink, text) = drive_once(b"a\n", candidate);
        assert_eq!(decisions, vec![Decision::Approve]);
        assert_eq!(sink.approved.len(), 1);
        assert_eq!(sink.approved[0].0, expected_kid);
        assert_eq!(sink.approved[0].1, public);
        assert!(sink.refused.is_empty());
        assert!(text.contains("Approved Pixel 7"), "{text}");
    }

    #[test]
    fn plain_enter_approves_nothing() {
        let (candidate, _public) = fake_candidate();
        let (decisions, sink, _text) = drive_once(b"\n", candidate);
        assert_eq!(decisions, vec![Decision::NotNow]);
        assert!(sink.approved.is_empty());
        assert!(sink.refused.is_empty());
    }

    #[test]
    fn eof_approves_nothing() {
        let (candidate, _public) = fake_candidate();
        let (decisions, sink, _text) = drive_once(&[], candidate);
        assert_eq!(decisions, vec![Decision::NotNow]);
        assert!(sink.approved.is_empty());
        assert!(sink.refused.is_empty());
    }

    #[test]
    fn refuse_then_yes_records_a_permanent_refusal() {
        let (candidate, _public) = fake_candidate();
        let expected_kid = candidate.kid.clone();
        let (decisions, sink, _text) = drive_once(b"r\ny\n", candidate);
        assert_eq!(decisions, vec![Decision::Refuse { permanent: true }]);
        assert!(sink.approved.is_empty());
        assert_eq!(sink.refused, vec![expected_kid]);
    }

    #[test]
    fn refuse_then_no_is_not_permanent() {
        let (candidate, _public) = fake_candidate();
        let (decisions, sink, _text) = drive_once(b"r\n\n", candidate);
        assert_eq!(decisions, vec![Decision::Refuse { permanent: false }]);
        assert!(sink.refused.is_empty());
    }

    #[test]
    fn question_shows_full_fingerprint_matching_browser_display() {
        // The browser's "Publish my fingerprint" panel shows `key.kid`
        // verbatim; the prompt must show the same characters so the
        // side-by-side comparison is meaningful.
        let (candidate, _public) = fake_candidate();
        let question = candidate_question(&candidate);
        assert!(question.contains(&candidate.kid), "missing kid: {question}");
        assert!(question.contains("Pixel 7"), "{question}");
        assert!(question.contains("[a] approve"), "{question}");
    }

    #[test]
    fn headless_block_lists_hints_for_every_candidate() {
        let (c1, _) = fake_candidate();
        let (c2, _) = fake_candidate();
        let mut output = Vec::new();
        write_headless_block(&mut output, Some(8089), &[c1.clone(), c2.clone()]).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("No terminal"), "{text}");
        assert!(text.contains(&c1.kid), "{text}");
        assert!(text.contains(&c2.kid), "{text}");
        assert!(text.contains("localhost:8089"), "{text}");
    }

    #[test]
    fn headless_block_is_empty_when_nothing_is_waiting() {
        let mut output = Vec::new();
        write_headless_block(&mut output, Some(8089), &[]).unwrap();
        assert!(output.is_empty(), "output must be silent: {output:?}");
    }

    #[test]
    fn prompt_browser_grants_match_the_local_approve_button() {
        // The brief: the prompt must grant the same access as the local
        // page's Approve button. The frontend builds that from `permissions`
        // (LocalHostTrust.tsx); this list is kept equal to those caps and
        // each one must be enrollable by the trust handler.
        for cap in PROMPT_BROWSER_GRANTS {
            assert!(
                super::super::web::is_enrollable_owner_cap(cap),
                "prompt would try to enroll a cap the trust handler rejects: {cap}"
            );
        }
        for expected in [
            "history.read",
            "session.write",
            "session.start",
            "session.reopen",
            "session.pr_comment",
            "session.manage_sharing",
            "host.settings_read",
            "host.settings_write",
            "passkey.manage",
            "browser_trust.manage",
        ] {
            assert!(
                PROMPT_BROWSER_GRANTS.contains(&expected),
                "prompt must grant {expected}"
            );
        }
    }

    /// Captures the exact bytes a terminal start writes for one waiting
    /// browser key when the owner picks each answer. Fails without this PR
    /// (no such prompt exists today).
    #[test]
    fn captured_terminal_output_for_each_answer() {
        fn run(answer: &[u8]) -> String {
            let (candidate, _public) = fake_candidate();
            let mut writer = Vec::new();
            let mut input = std::io::Cursor::new(answer.to_vec());
            let mut sink = FakeSink {
                approved: Vec::new(),
                refused: Vec::new(),
            };
            drive(&mut input, &mut writer, &[candidate], &mut sink).unwrap();
            String::from_utf8(writer).unwrap()
        }
        for (label, text) in [
            ("[a] approve", run(b"a\n")),
            ("[Enter] not now", run(b"\n")),
            ("[r] refuse, permanent", run(b"r\ny\n")),
            ("[r] refuse, this time only", run(b"r\n\n")),
        ] {
            assert!(text.contains("Pixel 7"), "{label}: {text}");
            if std::env::var("CAPTURE").is_ok() {
                println!("--- {label} ---\n{text}");
            }
        }
    }

    #[test]
    fn captured_headless_output() {
        let (candidate, _public) = fake_candidate();
        let mut output = Vec::new();
        write_headless_block(&mut output, Some(8089), std::slice::from_ref(&candidate)).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("No terminal"), "{text}");
        assert!(text.contains(&candidate.kid), "{text}");
        assert!(text.contains("Waiting for approval"), "{text}");
        if std::env::var("CAPTURE").is_ok() {
            println!("--- no terminal ---\n{text}");
        }
    }

    #[test]
    fn captured_listing_failure_output() {
        let error = anyhow::Error::msg("listing browser keys timed out: deadline has elapsed");
        let line = describe_listing_error(&error);
        assert!(line.contains("Cannot list browser keys"), "{line}");
        assert!(line.contains("The host keeps running"), "{line}");
        if std::env::var("CAPTURE").is_ok() {
            println!("--- listing failed ---\n{line}");
        }
    }

    #[test]
    fn approving_clears_a_permanent_refusal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("runtime");
        authz::ensure_dir(&dir).unwrap();
        let (public, kid) = fresh_es256_key();
        let candidate = Candidate {
            kid: kid.clone(),
            public_key_b64: STANDARD.encode(&public),
            public_key: public,
            label: "Pixel 7".into(),
            created_at: String::new(),
        };
        let mut store = Store::open(&dir).unwrap();
        store
            .refuse_browser_key(&candidate.kid, &candidate.label, now_secs())
            .unwrap();
        assert!(store
            .refused_browser_keys()
            .unwrap()
            .iter()
            .any(|r| r.kid == candidate.kid));
        drop(store);
        let mut sink = LiveSink { dir: dir.clone() };
        sink.approve(&candidate).unwrap();
        let store = Store::open(&dir).unwrap();
        assert!(!store
            .refused_browser_keys()
            .unwrap()
            .iter()
            .any(|r| r.kid == candidate.kid));
        assert!(super::super::access_metadata::list(&dir)
            .unwrap()
            .iter()
            .any(|c| c.kid == candidate.kid && !c.revoked));
    }

    #[test]
    fn permanent_refusal_survives_a_restart_and_hides_the_candidate() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("runtime");
        authz::ensure_dir(&dir).unwrap();
        let (entry, _public, kid) = directory_entry("Pixel 7");
        {
            let mut store = Store::open(&dir).unwrap();
            store
                .refuse_browser_key(&kid, "Pixel 7", now_secs())
                .unwrap();
        }
        // "Restart": open a fresh Store against the same directory.
        let store = Store::open(&dir).unwrap();
        let refused: Vec<String> = store
            .refused_browser_keys()
            .unwrap()
            .into_iter()
            .map(|r| r.kid)
            .collect();
        assert_eq!(refused, vec![kid]);
        assert!(candidates(&[entry], &[], &refused).is_empty());
    }
}
