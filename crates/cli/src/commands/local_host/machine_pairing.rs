//! Guided machine pairing at host startup.
//!
//! When an interactive host starts, it first prints this machine's fingerprint
//! and label, then walks through each of the owner's other machines that is not
//! paired here and was not permanently refused here. For every candidate the
//! owner compares the shown fingerprint with the one that machine's host printed
//! for itself, then answers pair / not now / refuse. A refusal may be made
//! permanent; the record is bound to the exact identity key, not the name, so a
//! new key for the same label is offered again.
//!
//! The server and the account only suggest candidates; a pairing happens only
//! when the owner types yes in this terminal for the exact key shown.
//!
//! Headless hosts (no stdin TTY, wrapped, scripted) never prompt. They print
//! one hint line per candidate so the owner can run
//! `conversations machine pair <fingerprint>` instead.
//!
//! Unlike the browser onboarding prompt, this one does fire in a cmux-controlled
//! pane and under `CONVERSATIONS_HOST_CONTROL=1`: in both shapes the host's own
//! pane owns stdin while the daemon is serving (the daemon reads the unix
//! socket, not stdin), and the shell handed to `host ... shell -- …` only ever
//! runs after the daemon returns, so the prompt and that shell never read the
//! same stdin. `CONVERSATIONS_WRAPPED` still suppresses the prompt (a wrapped
//! terminal is an agent surface, not the host's own pane).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};

use super::authz::{
    self,
    store::{now_secs, PairedMachine, Store},
};
use super::machines::{self, fingerprint, Card, Listed, Net};

/// Opt-out for scripted terminals that must never see a prompt.
const OPT_OUT: &str = "CONVERSATIONS_NO_STARTUP_PAIRING";

/// Serializes dialoguer-style prompts across startup-prompt threads so the
/// browser onboarding prompt and the machine pairing prompt do not fight over
/// the terminal. Both threads acquire it before writing or reading.
pub(super) fn terminal_lock() -> &'static Mutex<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    &LOCK
}

/// Whether this host start may prompt. A foreground host on a real terminal,
/// never a wrapped or scripted one. Unlike the browser-onboarding guard this
/// does not exclude `cmux` or `CONVERSATIONS_HOST_CONTROL`: in both shapes the
/// daemon pane still owns stdin (the daemon reads the unix socket, not stdin)
/// and any shell handed to `host … shell -- …` runs only after the daemon
/// returns, so the prompt and the shell never read the same stdin.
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

/// A machine the startup prompt may offer to pair with here.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub label: String,
    pub card: Card,
}

/// What the owner picked for one candidate at the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Pair,
    NotNow,
    Refuse,
    RefusePermanently,
}

/// Pick the machines to offer: cards the server listed that are not paired here
/// and not permanently refused here.
pub(super) fn candidates(
    listed: &[Listed],
    paired_here: &[PairedMachine],
    refused_here: &[String],
) -> Vec<Candidate> {
    let paired_ids: std::collections::HashSet<&str> =
        paired_here.iter().map(|m| m.host_id.as_str()).collect();
    let refused_ids: std::collections::HashSet<&str> =
        refused_here.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for item in listed {
        if item.this_machine || item.paired || paired_ids.contains(item.host_id.as_str()) {
            continue;
        }
        if refused_ids.contains(item.host_id.as_str()) {
            continue;
        }
        let Some(card) = item.card.clone() else {
            continue;
        };
        out.push(Candidate {
            host_id: item.host_id.clone(),
            host_key: card.host_key.clone(),
            label: item.label.clone(),
            card,
        });
    }
    out
}

/// Writes a line that identifies this machine to the owner, in the exact form
/// `machine list` uses, so the fingerprints that have to match side-by-side
/// read the same on every surface.
pub(super) fn write_self_banner<W: Write>(
    writer: &mut W,
    own_host_id: &str,
    own_label: &str,
) -> std::io::Result<()> {
    writeln!(
        writer,
        "\nThis machine: {}  {}  (this machine)",
        fingerprint(own_host_id),
        own_label
    )
}

/// One candidate line printed to a non-terminal startup. Matches the form a
/// caller would copy-paste as `conversations machine pair <fingerprint>`.
pub(super) fn write_hint<W: Write>(writer: &mut W, candidate: &Candidate) -> std::io::Result<()> {
    writeln!(
        writer,
        "  {}  {}  (not paired)\n    pair with: conversations machine pair {}",
        fingerprint(&candidate.host_id),
        candidate.label,
        fingerprint(&candidate.host_id)
    )
}

/// The question text the owner answers for one candidate. Kept separate from
/// `prompt_candidate` so tests can assert the wording without a real reader.
pub(super) fn candidate_question(candidate: &Candidate) -> String {
    format!(
        "\nAnother machine of yours is online:\n  {}  {}\n  Compare this fingerprint with the one `{}`'s host printed at its own startup (or `conversations machine list` there).\n[p] pair here  [n] not now  [r] refuse\n> ",
        fingerprint(&candidate.host_id),
        candidate.label,
        candidate.label,
    )
}

/// The follow-up question after `r`: whether to refuse permanently.
pub(super) fn refuse_permanent_question(candidate: &Candidate) -> String {
    format!(
        "Refuse {} permanently? (y = never offer this exact key again, N = ask again at next startup)\n> ",
        candidate.label
    )
}

/// Read one answer for `candidate` from `reader`. Default on plain Enter or EOF
/// is `NotNow`; nothing is ever paired without an explicit yes.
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
        // EOF: treat as "not now", never as pair.
        return Ok(Answer::NotNow);
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "p" | "pair" | "y" | "yes" => Ok(Answer::Pair),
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
        // "", "n", "no", "later", anything else → not now.
        _ => Ok(Answer::NotNow),
    }
}

/// What a dry-run of the prompt would do for one candidate. Used by tests to
/// drive the prompt loop without a real terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Decision {
    Pair,
    NotNow,
    Refuse { permanent: bool },
}

impl From<Answer> for Decision {
    fn from(answer: Answer) -> Self {
        match answer {
            Answer::Pair => Decision::Pair,
            Answer::NotNow => Decision::NotNow,
            Answer::Refuse => Decision::Refuse { permanent: false },
            Answer::RefusePermanently => Decision::Refuse { permanent: true },
        }
    }
}

/// Side effects a prompt execution performs: used by tests and by the live
/// startup path to share one driver.
pub(super) trait PromptSink {
    fn pair(&mut self, card: &Card) -> Result<String>;
    fn refuse_permanent(&mut self, candidate: &Candidate) -> Result<()>;
}

/// Run the prompt loop against `candidates` with `reader`/`writer` and a `sink`
/// that pairs or records a refusal. Returns the decisions in order so tests can
/// assert them.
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
            Answer::Pair => {
                let credential = sink.pair(&candidate.card)?;
                writeln!(
                    writer,
                    "Paired {}: it now has full control of this machine. Credential: {credential}",
                    candidate.label
                )?;
            }
            Answer::NotNow => {
                writeln!(
                    writer,
                    "Not paired. {} will be offered again at the next startup.",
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
                    "Refused permanently. {} will not be offered again until you run `conversations machine pair {}`.",
                    candidate.label,
                    fingerprint(&candidate.host_id),
                )?;
            }
        }
        decisions.push(Decision::from(answer));
    }
    Ok(decisions)
}

/// Writes the headless hint block used when the host cannot prompt.
pub(super) fn write_headless_block<W: Write>(
    writer: &mut W,
    own_host_id: &str,
    own_label: &str,
    candidates: &[Candidate],
) -> std::io::Result<()> {
    write_self_banner(writer, own_host_id, own_label)?;
    if candidates.is_empty() {
        writeln!(writer, "No other machines are waiting to be paired.")?;
        return Ok(());
    }
    writeln!(
        writer,
        "No terminal: skipping the pairing prompt. {} unpaired machine(s):",
        candidates.len()
    )?;
    for candidate in candidates {
        write_hint(writer, candidate)?;
    }
    Ok(())
}

/// The live sink the startup thread uses to apply a decision.
struct LiveSink {
    dir: PathBuf,
    server: String,
}

impl PromptSink for LiveSink {
    fn pair(&mut self, card: &Card) -> Result<String> {
        // Reuse the exact code path `machine pair <fingerprint>` goes through,
        // so the owner gets the same result text and the same spread behaviour.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let http = reqwest::Client::new();
        let cookie = crate::credentials::cookie_for(&self.server);
        let net = Net {
            http: &http,
            server: &self.server,
            cookie: cookie.as_deref(),
        };
        let outcome = runtime
            .block_on(machines::pair_listed(&net, &self.dir, &card.host_id))
            .context("pairing this machine")?;
        Ok(outcome.credential)
    }

    fn refuse_permanent(&mut self, candidate: &Candidate) -> Result<()> {
        authz::ensure_dir(&self.dir)?;
        let mut store = Store::open(&self.dir)?;
        store.refuse_machine(&candidate.host_key, &candidate.label, now_secs())?;
        Ok(())
    }
}

/// Snapshot of what this machine looks like when the prompt starts, built with
/// a short-lived network call. Isolated so tests exercise the driver without
/// touching the server.
pub(super) struct Snapshot {
    pub own_host_id: String,
    pub own_label: String,
    pub candidates: Vec<Candidate>,
}

/// The startup error that is printed, not fatal: the host keeps running.
pub(super) fn describe_listing_error(error: &anyhow::Error) -> String {
    format!(
        "Cannot list your machines right now: {error:#}. The host keeps running; try `conversations machine list` later."
    )
}

async fn snapshot(net: &Net<'_>, dir: &Path) -> Result<Snapshot> {
    let listed = tokio::time::timeout(
        Duration::from_secs(10),
        machines::account_machines(net, dir),
    )
    .await
    .context("listing your machines timed out")??;
    let (own_host_id, own_label, paired_here, refused_here) = {
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(
            move || -> Result<(String, String, Vec<PairedMachine>, Vec<String>)> {
                authz::ensure_dir(&dir)?;
                let mut store = Store::open(&dir)?;
                let host_id = store.host_id()?;
                let label = machines::machine_name();
                let paired = store.paired_machines()?;
                let refused: Vec<String> = store
                    .refused_machines()?
                    .into_iter()
                    .map(|m| m.host_id)
                    .collect();
                Ok((host_id, label, paired, refused))
            },
        )
        .await??
    };
    // The brief overrides whatever the listing put under the local label: we
    // use the live scutil/hostname value here, matching `machine list`.
    let own_label = if own_label.is_empty() {
        listed
            .iter()
            .find(|m| m.host_id == own_host_id)
            .map(|m| m.label.clone())
            .unwrap_or_default()
    } else {
        own_label
    };
    let candidates = candidates(&listed, &paired_here, &refused_here);
    Ok(Snapshot {
        own_host_id,
        own_label,
        candidates,
    })
}

/// Offer the startup pairing prompt on a detached thread when this start is
/// interactive. Returns at once so the daemon keeps serving while the owner
/// answers; keep the returned guard until the host stops so the terminal state
/// is restored on shutdown even if a prompt was still open.
pub(super) fn offer(dir: &Path, server: &str) -> Option<super::onboarding::TerminalRestore> {
    let env = |name: &str| std::env::var(name).ok();
    let stdin_tty =
        std::io::IsTerminal::is_terminal(&std::io::stdin()) && super::onboarding::foreground();
    let stderr_tty = std::io::IsTerminal::is_terminal(&std::io::stderr());
    if !interactive(stdin_tty, stderr_tty, env) {
        // No prompt. Still print the hint block so the owner sees what is
        // waiting; a listing failure is logged and swallowed.
        let (dir, server) = (dir.to_path_buf(), server.to_owned());
        std::thread::Builder::new()
            .name("machine-pairing-hint".into())
            .spawn(move || run_headless(&dir, &server))
            .ok()?;
        return None;
    }
    let restore = super::onboarding::capture_terminal()?;
    let (dir, server) = (dir.to_path_buf(), server.to_owned());
    std::thread::Builder::new()
        .name("machine-pairing".into())
        .spawn(move || {
            let _guard = terminal_lock().lock().unwrap_or_else(|e| e.into_inner());
            if let Err(error) = run_interactive(&dir, &server) {
                eprintln!(
                    "Machine pairing prompt stopped: {error:#}. The host keeps running; pair later with `conversations machine pair <fingerprint>`."
                );
            }
        })
        .ok()?;
    Some(restore)
}

fn run_headless(dir: &Path, server: &str) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Machine pairing hint skipped: {error:#}. The host keeps running.");
            return;
        }
    };
    let http = reqwest::Client::new();
    let cookie = crate::credentials::cookie_for(server);
    let net = Net {
        http: &http,
        server,
        cookie: cookie.as_deref(),
    };
    let snapshot = match runtime.block_on(snapshot(&net, dir)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("{}", describe_listing_error(&error));
            return;
        }
    };
    let mut stderr = std::io::stderr().lock();
    let _ = write_headless_block(
        &mut stderr,
        &snapshot.own_host_id,
        &snapshot.own_label,
        &snapshot.candidates,
    );
}

fn run_interactive(dir: &Path, server: &str) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let http = reqwest::Client::new();
    let cookie = crate::credentials::cookie_for(server);
    let net = Net {
        http: &http,
        server,
        cookie: cookie.as_deref(),
    };
    let snapshot = match runtime.block_on(snapshot(&net, dir)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            eprintln!("{}", describe_listing_error(&error));
            return Ok(());
        }
    };
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut stderr = std::io::stderr().lock();
    write_self_banner(&mut stderr, &snapshot.own_host_id, &snapshot.own_label)?;
    if snapshot.candidates.is_empty() {
        writeln!(stderr, "No other machines are waiting to be paired.")?;
        return Ok(());
    }
    let mut sink = LiveSink {
        dir: dir.to_path_buf(),
        server: server.to_owned(),
    };
    drive(&mut reader, &mut stderr, &snapshot.candidates, &mut sink)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::local_host::machines::Card;
    use conversations_core::host_relay::Signed;

    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn prompts_only_on_a_plain_interactive_terminal() {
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

    /// Regression for the reviewer finding: the user's real Mac start wires
    /// `CONVERSATIONS_HOST_CONTROL=1` and the Backend::Cmux client into the
    /// daemon, and the previous `interactive()` excluded both, so the prompt
    /// would silently fall back to the headless hint even with a real terminal.
    /// This test fails without the `interactive()` fix.
    #[test]
    fn cmux_shell_with_host_control_still_prompts() {
        let vars: &'static [(&'static str, &'static str)] =
            Box::leak(vec![("CONVERSATIONS_HOST_CONTROL", "1")].into_boxed_slice());
        assert!(interactive(true, true, env(vars)));
    }

    fn fake_card(host_id: &str, label: &str) -> Card {
        let key = vec![0u8; 32];
        Card {
            host_id: host_id.into(),
            host_key: key.clone(),
            agent_key: key,
            label: label.into(),
            signed: Signed {
                p: String::new(),
                s: String::new(),
            },
        }
    }

    fn listed(host_id: &str, label: &str, paired: bool, this_machine: bool) -> Listed {
        Listed {
            fingerprint: fingerprint(host_id),
            host_id: host_id.into(),
            label: label.into(),
            this_machine,
            paired,
            refused: false,
            card: Some(fake_card(host_id, label)),
        }
    }

    fn paired_row(host_id: &str, label: &str) -> PairedMachine {
        PairedMachine {
            host_id: host_id.into(),
            host_key: vec![0u8; 32],
            agent_kid: "k".into(),
            label: label.into(),
            paired_at: 0,
        }
    }

    #[test]
    fn candidates_skips_this_machine_paired_and_refused() {
        let items = [
            listed("own-xxxx", "This", false, true),
            listed("abcd-1111-2222-3333-4444", "Laptop", false, false),
            listed("eeee-2222-3333-4444-5555", "Server", true, false),
            listed("ffff-3333-4444-5555-6666", "Desk", false, false),
        ];
        let paired = [paired_row("ffff-3333-4444-5555-6666", "Desk")];
        let refused = ["abcd-1111-2222-3333-4444".to_owned()];
        let candidates = candidates(&items, &paired, &refused);
        assert!(
            candidates.is_empty(),
            "all offered machines were excluded, got {candidates:?}"
        );
    }

    #[test]
    fn a_refused_label_with_a_different_key_is_offered_again() {
        // Same label, different identity key. The refusal row is keyed by
        // host_id, so the new key must still appear as a candidate.
        let items = [listed("cccc-1111-2222-3333-4444", "Laptop", false, false)];
        // Old key under the same label is refused:
        let refused = ["old-aaaa-1111-2222-3333-4444".to_owned()];
        let candidates = candidates(&items, &[], &refused);
        let labels: Vec<_> = candidates.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["Laptop"],
            "a changed identity key under a known name must be offered as a fresh candidate"
        );
    }

    #[test]
    fn candidates_includes_only_unpaired_non_refused_machines() {
        let items = [
            listed("aaaa-1111-1111-1111-1111", "Laptop", false, false),
            listed("bbbb-2222-2222-2222-2222", "Server", false, false),
        ];
        let candidates = candidates(&items, &[], &[]);
        let labels: Vec<_> = candidates.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["Laptop", "Server"]);
    }

    struct FakeSink {
        pub paired: Vec<String>,
        pub refused: Vec<String>,
    }

    impl PromptSink for FakeSink {
        fn pair(&mut self, card: &Card) -> Result<String> {
            self.paired.push(card.host_id.clone());
            Ok(format!("cred-{}", card.host_id))
        }
        fn refuse_permanent(&mut self, candidate: &Candidate) -> Result<()> {
            self.refused.push(candidate.host_id.clone());
            Ok(())
        }
    }

    fn fake_candidate(host_id: &str, label: &str) -> Candidate {
        Candidate {
            host_id: host_id.into(),
            host_key: vec![0u8; 32],
            label: label.into(),
            card: fake_card(host_id, label),
        }
    }

    #[test]
    fn explicit_yes_pairs_exactly_that_key() {
        let candidates = vec![fake_candidate("aaaa-1111-2222-3333-4444", "Laptop")];
        let mut input = std::io::Cursor::new(b"p\n".to_vec());
        let mut output = Vec::new();
        let mut sink = FakeSink {
            paired: Vec::new(),
            refused: Vec::new(),
        };
        let decisions = drive(&mut input, &mut output, &candidates, &mut sink).unwrap();
        assert_eq!(decisions, vec![Decision::Pair]);
        assert_eq!(sink.paired, vec!["aaaa-1111-2222-3333-4444"]);
        assert!(sink.refused.is_empty());
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("Paired Laptop"), "output: {text}");
    }

    #[test]
    fn plain_enter_pairs_nothing() {
        let candidates = vec![fake_candidate("aaaa-1111-2222-3333-4444", "Laptop")];
        let mut input = std::io::Cursor::new(b"\n".to_vec());
        let mut output = Vec::new();
        let mut sink = FakeSink {
            paired: Vec::new(),
            refused: Vec::new(),
        };
        let decisions = drive(&mut input, &mut output, &candidates, &mut sink).unwrap();
        assert_eq!(decisions, vec![Decision::NotNow]);
        assert!(sink.paired.is_empty());
        assert!(sink.refused.is_empty());
    }

    #[test]
    fn eof_pairs_nothing() {
        let candidates = vec![fake_candidate("aaaa-1111-2222-3333-4444", "Laptop")];
        let mut input = std::io::Cursor::new(Vec::<u8>::new());
        let mut output = Vec::new();
        let mut sink = FakeSink {
            paired: Vec::new(),
            refused: Vec::new(),
        };
        let decisions = drive(&mut input, &mut output, &candidates, &mut sink).unwrap();
        assert_eq!(decisions, vec![Decision::NotNow]);
        assert!(sink.paired.is_empty());
    }

    #[test]
    fn refuse_then_yes_records_a_permanent_refusal() {
        let candidates = vec![fake_candidate("aaaa-1111-2222-3333-4444", "Laptop")];
        let mut input = std::io::Cursor::new(b"r\ny\n".to_vec());
        let mut output = Vec::new();
        let mut sink = FakeSink {
            paired: Vec::new(),
            refused: Vec::new(),
        };
        let decisions = drive(&mut input, &mut output, &candidates, &mut sink).unwrap();
        assert_eq!(decisions, vec![Decision::Refuse { permanent: true }]);
        assert!(sink.paired.is_empty());
        assert_eq!(sink.refused, vec!["aaaa-1111-2222-3333-4444"]);
    }

    #[test]
    fn refuse_then_no_is_not_permanent() {
        let candidates = vec![fake_candidate("aaaa-1111-2222-3333-4444", "Laptop")];
        let mut input = std::io::Cursor::new(b"r\n\n".to_vec());
        let mut output = Vec::new();
        let mut sink = FakeSink {
            paired: Vec::new(),
            refused: Vec::new(),
        };
        let decisions = drive(&mut input, &mut output, &candidates, &mut sink).unwrap();
        assert_eq!(decisions, vec![Decision::Refuse { permanent: false }]);
        assert!(sink.refused.is_empty());
    }

    #[test]
    fn headless_block_lists_hints_for_every_candidate() {
        let candidates = vec![
            fake_candidate("aaaa-1111-2222-3333-4444", "Laptop"),
            fake_candidate("bbbb-5555-6666-7777-8888", "Server"),
        ];
        let mut output = Vec::new();
        write_headless_block(&mut output, "own-00000000000000000000", "Mac", &candidates).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("This machine"), "{text}");
        assert!(text.contains("Laptop"), "{text}");
        assert!(text.contains("conversations machine pair"), "{text}");
    }

    #[test]
    fn self_banner_matches_machine_list_shape() {
        let mut output = Vec::new();
        write_self_banner(&mut output, "abcdabcdabcdabcdabcdabcdabcd", "Mac").unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(
            text.contains("abcd-abcd-abcd-abcd-abcd"),
            "fingerprint grouping: {text}"
        );
        assert!(text.contains("Mac"), "{text}");
        assert!(text.contains("(this machine)"), "{text}");
    }

    /// Captures the exact bytes a terminal start writes for one unpaired
    /// machine when the owner picks each answer, so the review can see the
    /// shape the user will see. Fails without the `candidate_question`
    /// simplification (finding 3).
    #[test]
    fn captured_terminal_output_for_each_answer() {
        fn run(answer: &[u8]) -> String {
            let candidates = vec![fake_candidate("eeeeffff11112222333344445555", "Coder")];
            let mut writer = Vec::new();
            write_self_banner(&mut writer, "abcdabcdabcdabcdabcdabcd", "Mac").unwrap();
            let mut input = std::io::Cursor::new(answer.to_vec());
            let mut sink = FakeSink {
                paired: Vec::new(),
                refused: Vec::new(),
            };
            drive(&mut input, &mut writer, &candidates, &mut sink).unwrap();
            String::from_utf8(writer).unwrap()
        }
        for (label, text) in [
            ("[p] pair", run(b"p\n")),
            ("[Enter] not now", run(b"\n")),
            ("[r] refuse, permanent", run(b"r\ny\n")),
            ("[r] refuse, this time only", run(b"r\n\n")),
        ] {
            // The wording from finding 3 must not reappear.
            assert!(
                !text.contains("already paired this machine"),
                "the removed branch must not render: {text}"
            );
            if std::env::var("CAPTURE").is_ok() {
                println!("--- {label} ---\n{text}");
            }
        }
    }

    /// Captures the bytes a `shell --` or any non-terminal start writes when
    /// the listing succeeds but no terminal is available. The shape is the
    /// same as before finding 1, only the trigger changed (cmux /
    /// `CONVERSATIONS_HOST_CONTROL` no longer force this path).
    #[test]
    fn captured_headless_output() {
        let candidates = vec![fake_candidate("eeeeffff11112222333344445555", "Coder")];
        let mut output = Vec::new();
        write_headless_block(&mut output, "abcdabcdabcdabcdabcdabcd", "Mac", &candidates).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("No terminal"), "{text}");
        assert!(
            text.contains("conversations machine pair eeee-ffff-1111-2222-3333"),
            "{text}"
        );
        if std::env::var("CAPTURE").is_ok() {
            println!("--- no terminal ---\n{text}");
        }
    }

    /// Captures the single line printed when the listing fails or times out:
    /// the host keeps running and the owner is pointed at `machine list`.
    /// This is the message the bounded `snapshot()` timeout surfaces when
    /// the server does not answer in time.
    #[test]
    fn captured_listing_failure_output() {
        let error = anyhow::Error::msg("listing your machines timed out: deadline has elapsed");
        let line = describe_listing_error(&error);
        assert!(line.contains("Cannot list your machines"), "{line}");
        assert!(line.contains("The host keeps running"), "{line}");
        assert!(line.contains("conversations machine list"), "{line}");
        if std::env::var("CAPTURE").is_ok() {
            println!("--- listing failed ---\n{line}");
        }
    }
}
