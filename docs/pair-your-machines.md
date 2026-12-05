# Pair your own machines

Pair your machines once, and each one gets full control of the others. It
can start, reopen, read and type into every session on the other machine,
manage sharing and settings, and send messages there. That covers sessions
started later too, so a new session, share or handoff needs no further
approval.

Pairing is the only step that grants anything. Signing in to the same
account does not: the server lists your account's machines, but each
machine trusts another only once you pair it.

## Prerequisites

- **Every machine runs a host** signed in to the same account and server:

  ```sh
  export CONVERSATIONS_SERVER=https://conversations.example.com
  conversations login
  conversations host
  ```

- **Each host presents its machine card** when it connects. A card is
  signed by the machine's identity key and names the key that machine signs
  operations with, plus the machine's name. Hosts from before this release
  have no card and are not listed.

## Pair at startup (the host walks you through it)

The quickest way, if you already have hosts running on each machine signed in
to the same account. When a host starts on an interactive terminal it prints
this machine's fingerprint, then walks you through every other machine on
your account that is not paired here yet. For each one it shows the other
machine's fingerprint and asks you to compare it with the fingerprint that
machine's host printed at its own startup (or `conversations machine list`
there):

```
This machine: abcd-abcd-abcd-abcd-abcd  "Mac"  (this machine)

Account directory machine suggestion. Ownership is unverified.
Claimed label: "Coder"
Compare with the other host's startup fingerprint:
eeee-ffff-1111-2222-3333
[p] pair here  [n] not now  [r] refuse
>
```

- `p` pairs through the same code path as `conversations machine pair`: the
  machine gets full control of this one, and the pairing is passed on to
  machines already paired here. After comparing the fingerprint on both
  machines, type `p` or `pair`. The prompt also accepts `y` and `yes`.
- Plain Enter (or EOF) means "not now": the machine is offered again at the
  next startup. The default on EOF or an empty line is never "pair".
- `r` refuses this time, then asks whether to refuse permanently. A
  permanent refusal is bound to that exact identity key (not the name) and
  the machine is not offered here again until you clear it.

Boot on the other machine next and the same prompt offers this one.

The prompt also fires from a cmux pane and under
`CONVERSATIONS_HOST_CONTROL=1` — the shapes `host ... shell -- …` uses on a
Mac that drives its host from cmux. The daemon reads the local socket, not
stdin, so the prompt owns the terminal while the host serves. Any shell
handed after `shell --` runs only after the daemon returns, so the two never
read the same stdin.

If you start the host with `tmux new -d -s conversations-host 'conversations
host'`, the host serves immediately and the prompt waits for you to attach
and answer (`tmux attach -t conversations-host`). The daemon keeps serving
and reaching the browser while the prompt is open.

A refused machine stays visible in `conversations machine list` as `refused`
(or `refused, offline` when it is not online). `conversations machine pair
<fingerprint>` on it clears the refusal and pairs it, so you can always
recover from a refusal you did not mean.

When the host runs without a terminal (a service manager or
over SSH with no TTY), it prints one hint line per waiting machine instead of
prompting, and never pairs anything by itself:

```
This machine: abcd-abcd-abcd-abcd-abcd  "Mac"  (this machine)
No terminal: skipping the pairing prompt. 1 unpaired machine(s):
  eeee-ffff-1111-2222-3333  Unverified account label: "Coder"  (not paired)
    pair with: conversations machine pair eeee-ffff-1111-2222-3333
```

Set `CONVERSATIONS_NO_STARTUP_PAIRING=1` to opt out of the prompt and the
hint block entirely.

## Pair from your phone (one tap)

This works when your browser already has **full control on every machine**
(every permission ticked when you approved it; see
[Give a browser access to your host](trust-onboarding.md)).

1. In the hosted app, open **Settings** → **Host access**.
2. Under **Pair my machines**, choose **Pair my machines**.

The browser signs one `machine.pair` for each machine, naming each of the
others. The identity keys come from the browser's own pairings, never from
the server. Each machine checks that the browser's key has full control
there and that the other machine signed its card, and only then pairs it.
A browser with less than full control is refused, because it can't give
away more than it holds.

## Pair at the machines (one click on each)

Use this when no device has full control on both machines yet.

1. On machine A, open the local host page (`conversations open`) →
   **Settings** → **Host access** → **Your machines**. It shows this
   machine's fingerprint and your account's other online machines.
2. Find machine B and compare its fingerprint with the one B's own page
   shows for itself. Tick the box and choose **Pair**.
3. Do the same on machine B for machine A.

You can do the same from a terminal:

```sh
conversations machine list            # this machine's fingerprint, and the others
conversations machine pair <fingerprint>
```

A fingerprint is the first 20 characters of the machine's host id, in groups
of four.

### A new machine meets all your machines

Pair a new machine with **one** of your machines and it is paired with all
of them. The machine you paired it on uses the full control it has on your
other machines to pass the new card on to each of them, and their cards on
to the new machine. If you pair from the new machine second, it introduces
itself and the other machine passes the pairing on then. A machine that is
offline is reported; pair it again once it is online.

## Discover sessions on paired machines

From an agent in a managed session, `sessions_list` searches every paired
machine, including private sessions, without publishing anything or asking
for another approval. It shows session titles and working directories, and
identifies each machine by its paired label and fingerprint. Offline machines,
older hosts that do not support paired discovery, and hosts that refuse or
cannot answer are listed as unreachable.

If you let a guest type into a session through Conversations, including by
accepting messages from their agent, that session cannot discover or message
your paired machines. Your other machines also hide it from paired discovery
and cannot send it messages while the guest has typing access. Read-only
shares and publications leave paired tools available.

A fully approved browser, a full-access owner passkey and a paired machine
act as the owner on that host. The rule covers typing access granted through
Conversations. Anyone you let submit prompts directly to a harness on your
machine acts as you there. A guest who can direct an agent with shell access
can still use the shell with your local account's permissions.

Text an agent reads can steer it into using its tools (prompt injection). That
agent can list sessions and read their titles and directories on your paired
machines today. Full pairing trust also permits messaging and starting a
session in any directory the paired host can access, with any brief. The MCP
tools expose paired discovery and messaging. Handoffs still start locally. Pair
only machines you trust with all of this access.

## Messages between your machines

Use the session ID from `sessions_list` with `messages_send`. The sender asks
the paired hosts for their signed directories and sends the text over the
encrypted channel to the host that confirmed the ID. The receiving host records
the source machine and session, time, recipient agent and working directory.
Use `messages_receive` to read it, `reply_to` to answer and `messages_status`
to check delivery. Both hosts need paired messaging support. A discovery-only
0.76.x host can list its sessions but answers that it does not support paired
messaging. Hosts running 0.74.x or 0.75.x cannot provide a verified
directory. If two machines confirm the same session ID, the sender refuses
the ambiguous route.

## Browser access on paired machines

When you fully approve a browser fingerprint on one host, that host vouches for
the browser key on the machines paired with it. The key can read session
history, type, start sessions, and reopen sessions there. The receiving host's
key list shows which machine vouched for it. This also covers keys you approved
before pairing or before upgrading, once the source host starts and can reach
its peers.

Scoped typing keys and other limited approvals stay on the host that approved
them. Passkeys stay with their enrolling host's relying party. A host only
vouches for keys it independently approved. If A pairs with B and B pairs with
C, B does not forward A's browser vouch to C. An existing machine introduction
may establish a pairing between A and C, allowing A to vouch for the key there.

To remove an approval everywhere, revoke the key on the host that originally
approved it with `conversations credential revoke <credential-id>`. That host
keeps retrying the withdrawal across restarts and reports pending withdrawals
in its log. An offline peer still accepts
the browser key until it receives the withdrawal. If another host approved
the key independently, revoke it there as well to remove that access.

Unpairing a machine removes the vouches it made here. The preview lists the
affected keys, and independent approvals survive. To refuse further vouches
for a key on this host, revoke it here. In this host's local **Host access**
page, **Allow future vouches** clears that refusal. The key stays revoked
until a fresh vouch arrives from a current pairing.

Both hosts need Conversations v0.82.0 or later for browser vouching. On older
hosts, each browser still needs a local approval. Use the v0.82.2 web app or
later to verify a browser approval on a host with vouch records. See
[Migrate an existing host](migrate-existing-host.md) for upgrade steps.

## Unpair

On the local page choose **Unpair**, or run:

```sh
conversations machine unpair <fingerprint>
```

The CLI shows which approvals unpairing will withdraw and asks you to confirm.
For a machine or credential already present when the host upgrades, unpairing
withdraws the credential and all its grants, including session grants. Unknown historical
approvals are labeled in the preview.

If you separately enrolled an agent key and then paired its machine with this
version, unpairing withdraws the pairing and its descendants. The earlier
session grant continues. To withdraw the session grant first, use
`conversations credential revoke-session-grant <key-id> <session-id> session.write`.
The confirmation identifies the machine that will still have access.
Revoking the credential itself withdraws both paths.

The host refuses new work under a revoked grant and asks the terminal to
interrupt affected work. Sessions stay open. If a previously admitted write
is still in progress, the session waits for the terminal writer to drain
before it can use paired-machine tools.
It then asks the other machine to drop this one too. If that machine is
offline, unpair this machine there as well.

Pairing again later works. It gives fresh grants, so nothing queued under
the earlier pairing comes back.

## What full control means

A paired machine, and any agent running on it, can do on the other machine
everything you can do there. A compromised machine can therefore drive
your others until you unpair it. Pair only machines you own.

## Starting and ending sessions on another paired machine

Once two of your machines are paired, an agent on one can start a new coding
session on the other. In the `sessions_handoff` MCP tool, add the `machine`
parameter — the label or fingerprint of the paired target as `sessions_list`
shows it — and (optionally) `cwd`. The target host validates the working
directory, expands a leading `~` against its own HOME, and uses its own
launcher and settings. If no `cwd` is given, the target host uses its own
default startup folder. If the directory does not exist on the target, the
start fails with the target's own filesystem error.

The brief, agent, directory and idempotency key all travel inside the signed
envelope on the private channel. The relay sees only ciphertext and cannot
alter, replay or redirect a request without being refused. A retry with the
same idempotency key reuses the stored signed bytes and reports the same
child session id — no second child is ever started.

`sessions_end` on the returned session id ends the child on that paired
machine through the same private channel. Only the session that started it
may end it; a session that was marked guest-writable on the target cannot
be ended through this route.

