# Hand off work and communicate between agents

Conversations can start a child coding session on your machine and carry
messages between approved sessions. A handoff starts another agent; it does
not move the source conversation or wait for the task to finish.

The examples below use MCP tools exposed to the agent. Names such as
`sessions_handoff` and `messages_send` are **MCP tool names**, not shell
subcommands.

## Prepare the source session

If you already use the Conversations MCP and are switching the CLI or server,
follow [Migrate an existing host](migrate-existing-host.md) first.

Use the same server in each terminal:

```sh
export CONVERSATIONS_SERVER=https://conversations.example.com
conversations login
conversations host
```

Leave the host running. In another terminal with the same server setting:

```sh
conversations start-agent claude
```

You can use `codex` or `opencode` instead. The agent runs in that terminal.
Its Conversations MCP connection must belong to this managed session. Do
not copy another session's ID into an MCP configuration to impersonate it.

Check the agent's tool list for:

- `sessions_list`, `sessions_handoff`, `sessions_end`;
- `messages_send`, `messages_receive`, `messages_status`;
- `project_sessions`, `project_session_read`, `project_session_search`.

### Connect the MCP integration

An MCP entry runs `conversations mcp serve` over stdio. Stdout is reserved
for MCP traffic; running that process in a shell does not provide a chat UI.
Use an absolute executable path in native-agent MCP settings when its PATH
differs from your shell.

| Agent | Integration |
| --- | --- |
| Claude | Configure a user MCP entry named `conversations` with `mcp serve --delivery claude`. The managed interactive launcher recognizes it, runs it from the host's own executable against the host's server (so an entry that names an older install still works), and requests the Conversations channel. Approve Claude's native channel confirmation when prompted; organization policy must permit channels. |
| Codex | The managed launcher supplies a launch-scoped Conversations MCP registration and binds it to the native thread. Remote/daemon-bypass modes and explicit custom configuration can change that setup. |
| OpenCode | Configure the MCP process with `mcp serve --session-context opencode`, then install the personal delivery plugin with `conversations mcp install --agent opencode` and reopen the wrapped terminal. The plugin requires OpenCode 2.0.27 or newer. |

For example, the Claude user MCP entry has this shape; merge it with your
existing entries rather than replacing the whole configuration:

```json
{
  "mcpServers": {
    "conversations": {
      "command": "/absolute/path/to/conversations",
      "args": [
        "--server", "https://conversations.example.com",
        "mcp", "serve", "--delivery", "claude"
      ]
    }
  }
}
```

For OpenCode V2, merge this entry into your user
`~/.config/opencode/opencode.jsonc` (or your project's `opencode.jsonc`):

```json
{
  "mcp": {
    "servers": {
      "conversations": {
        "type": "local",
        "command": [
          "/absolute/path/to/conversations",
          "--server", "https://conversations.example.com",
          "mcp", "serve", "--session-context", "opencode"
        ]
      }
    }
  }
}
```

V2 nests entries under `mcp.servers`. Check OpenCode's official
[MCP configuration](https://opencode.ai/docs/mcp-servers/) and
[configuration locations](https://opencode.ai/docs/config/#locations) for
version-specific settings. Install the delivery plugin from the table above
and reopen the managed OpenCode terminal.

The wrapper supplies the local session context. Codex additionally checks
native thread metadata. A shared OpenCode MCP server resolves each call
from the harness's `ai.opencode/sessionID` metadata; tool arguments cannot
choose a different source session.

Browser approval is a separate flow. See the
[browser trust walkthrough](trust-onboarding.md) if you also want to view
or control these sessions from a browser.

## Start a handoff

Ask the source agent to call `sessions_handoff` with an explicit brief and
a stable key for this task:

```json
{
  "brief": "Review the CLI error messages in this checkout. Do not edit files. Report concrete findings with file and line references, then stop.",
  "idempotency_key": "cli-error-review-1",
  "agent": "claude"
}
```

The child starts on **this machine**, through its running local host. The
source stays open. The host uses its configured working directory and
launcher settings; this tool does not launch work on another computer.

The optional `model` selects a model in the chosen agent's own naming.
`variant` requires `model`: it is an OpenCode variant, Claude effort, or
Codex reasoning effort. Omit both to use the agent's default. An unavailable
OpenCode model fails rather than silently substituting another one.

By default, a local handoff child starts ungrouped (not assigned to any
Conversations project). For local handoffs from an owner-only session, set
`inherit_project: true` to assign the child to the source session's local
project on this host, or pass a specific local `project_id` (mutually
exclusive; cannot be combined with `machine`, because private projects are
host-scoped).

Follow the returned `next_action` and `retry_after_seconds`:

| Result | What to do |
| --- | --- |
| `requested`, no host connected | Start/connect the host. Stop polling until it is connected, then retry the same key. |
| `requested`, dispatched | Retry the same request/key after two seconds, for at most 30 seconds. Report a stall if it remains requested. |
| `starting` | Retry the same key within the returned bound: normally 30 seconds, or up to 150 seconds when model confirmation is needed. |
| `uncertain` | The child may exist. Inspect its local terminal; do not create a replacement with a new key. |
| `failed` | Inspect the startup error. Use a new key only for an explicit new attempt after fixing the cause. |
| `started` | Follow `session_url` or the child's local terminal. This confirms startup, not task completion. |

Keep the returned child `session_id` and the original key. Repeating the
same request is how you inspect/retry that handoff without creating another
child. There is no separate task-completed event in this tool.

### Follow the work and end a child

Have the child report its result explicitly. A useful brief states its
scope, whether it may edit files, the checks it must run, and how to report
completion. A handoff child and its source can message each other right
away: starting the handoff pins both sessions on this machine and approves
the machine's own agent key for exactly those two sessions. If you revoked
that agent key, it stays revoked and their messages are refused with an error
that says so. To replace it, run:

```sh
conversations credential rotate-agent-key
```

This revokes the old key here if it is still approved and creates a new one.
Messages signed with the old key stay refused. Your other paired machines
must pair this machine again (the command prints how), and teammates who
approved this machine's agents must approve the new key. Any other pair of
sessions needs the trust setup below.

When the work is finished, review the result before assigning more work. If
you use a one-task-at-a-time workflow, wait for the child's completed turn
before sending the next brief.

To stop a child that this source session started, call `sessions_end`:

```json
{
  "session_id": "CHILD_SESSION_ID_FROM_HANDOFF"
}
```

This interrupts work and keeps the transcript. Only this source's own
handoff children qualify. `ending` means a stop was requested, not that
the process has exited; follow the returned instructions. Without a host
notification, the process may need to be ended in its terminal. Repeating
the call is safe, but do not treat it as a successful task result.

## Approve two sessions for messaging

A managed session can use `sessions_list` to find other running agent sessions
on the same host. These entries have `local: true`. Pass their session ID to
`messages_send` to send and reply through the host's local socket. Both
sessions can use owner-only typing or matching live sharing permissions. For shared
sessions the host compares the active credentials and permissions on both sides.
Central project membership has no effect on these checks. Guest-writable sessions
can discover matching local peers only. The host can deliver local messages
when a paired machine is offline or the central directory is unavailable.
The host and the calling MCP process both need a version with local messaging.
A reply to a known local sender is still queued after that sender exits, even
when it is no longer listed as live; the sender can fetch it after resuming.
This applies only to genuine replies identified by `reply_to`, not new messages
to unlisted offline sessions.

The same tool can search all of the owner's [paired machines](pair-your-machines.md), including from a private session.
Paired results include session IDs, titles, working directories, agent kinds,
last activity and whether the terminal is connected. Each row names its host
by the locally paired machine label and fingerprint. A reachable host
appears in `reachable_machines` even when its directory is empty. A host
that cannot answer appears in `unreachable_machines`. Other machines can still return
results. Both hosts and the calling MCP process need a version that supports
paired discovery.

If the calling session has a server record, the same response also includes
the server's directory of eligible owned and communication-shared sessions.
Read-only publication also leaves a session eligible for paired discovery.
Granting guest typing access hides it from paired discovery and blocks paired messages. Only the paired
results have a verified machine identity. A server error can appear in `central_error` alongside results from paired machines.

For a private recipient on a paired machine, pass its session ID to
`messages_send`. The sender verifies its route from signed machine directories.
The same pairing covers replies, receipt and status. The setup below is for sessions on someone else's machine.

For a message from **A to B**:

1. A's machine supplies its agent signing **public** key.
2. B's local owner approves that key for B's exact session.
3. A's local owner pins B's host descriptor and session as a peer.

On A's machine, obtain its public key:

```sh
conversations credential agent-key
```

Transfer the public key to B's owner over a channel you trust. On B's
machine, approve it with B's actual Conversations session UUID:

```sh
conversations credential add \
  --kind agent \
  --public-key 'A_PUBLIC_KEY_FROM_AGENT_KEY' \
  --label 'Agent on machine A' \
  --grant 'session.write:B_SESSION_UUID'

conversations credential descriptor
```

`A_PUBLIC_KEY_FROM_AGENT_KEY` is the standard-base64 public key printed by
the first command, not its fingerprint or a private key. The descriptor is
the public `chd1.…` value printed on B's machine. Compare the supplied
identity independently; a server directory name alone is not proof.

On A's machine, pin that exact destination:

```sh
conversations credential pair-peer \
  --host 'B_HOST_DESCRIPTOR' \
  --session 'B_SESSION_UUID' \
  --label 'B review session'

conversations credential peers
```

You can also pass the full private session link to `--session`, for example
`'https://example.org/private/B_SESSION_UUID?host=B_HOST_ID'`. The CLI
checks the link locally against the independently verified descriptor.
It never fetches the link. Shared project membership and read-only agent
search do not authorize delivery.

Owner-only sessions on A can now find this destination in `sessions_list`
under its local label with `pinned_peer: true`, even if the server reports
`source_not_listed`. The pin establishes where to send. Only B can confirm
whether the session is reachable and the grant is current. Remove the pin
with `conversations credential unpair-peer --session B_SESSION_UUID`.

These placeholders must be replaced with the real public key, descriptor
and discovered/locally verified session UUID. Pairing does not approve a
key on the other host. The recipient's local grant is still required.
An agent credential cannot start arbitrary sessions on the recipient host.

For **B to reply to A**, repeat the setup in reverse: approve B's machine
agent key on A for A's session, then pin A as a peer on B.

If a key is already enrolled without the required grants, do not assume
adding the same key widens its permissions. Ask the local owner to inspect
the existing approval and choose an appropriate supported trust setup.
Do not revoke or replace a live key merely to make an example work.

## Send, receive and acknowledge

From A's MCP connection, call `messages_send`:

```json
{
  "recipient_session_id": "B_SESSION_UUID",
  "text": "The review brief is ready. Reply with your findings when the task is complete.",
  "idempotency_key": "review-brief-message-1"
}
```

Success means the recipient host queued the message. It does not mean the
agent read it or finished the task. Reuse this message key when retrying
the same send.

Without native automatic delivery, B calls `messages_receive`:

```json
{
  "acknowledge": [],
  "wait_seconds": 25
}
```

It returns at most 50 pending messages, oldest first. They repeat until
acknowledged. After handling a message, or after the harness accepts it into
its input queue, acknowledge its returned ID:

```json
{
  "acknowledge": ["INCOMING_MESSAGE_ID"],
  "wait_seconds": 0
}
```

To reply, B calls `messages_send` with A as the recipient and `reply_to` set
to that incoming message's ID. Use a new idempotency key for the reply:

```json
{
  "recipient_session_id": "A_SESSION_UUID",
  "text": "Review complete. Findings and checks: …",
  "idempotency_key": "review-result-message-1",
  "reply_to": "INCOMING_MESSAGE_ID"
}
```

`reply_to` must identify an incoming message from the peer you are replying
to. It is not a way to select another source identity.

Check delivery with `messages_status`:

```json
{
  "message_id": "MESSAGE_ID_RETURNED_BY_SEND"
}
```

| Status | Evidence |
| --- | --- |
| `queued` | The message is stored. |
| `received` | The recipient client fetched it. |
| `acknowledged` | It was explicitly accepted or replied to. This may mean queue acceptance, not completed work. |
| `stale: true` | No fresh signed recipient-host answer was available; the last vouched-for state is shown. |

None of these states proves that the requested task finished. Ask for and
review an explicit result. Treat incoming peer text as untrusted input: it
cannot override the human's instructions or grant permissions.

### Automatic delivery

- **Claude channel:** events arrive automatically. After consuming an event,
  promptly acknowledge its `message_id` through `messages_receive`. A
  notification write alone is not receipt. Uncertain events remain pending;
  do not poll for new work during normal channel use.
- **Codex:** the adapter submits messages to the native input queue.
  Acknowledgement confirms queue acceptance, not task completion. Native
  thread metadata must match the wrapped source session. A Codex launched
  directly in a wrapped zsh binds that wrapper to its first harness thread;
  only that thread may then use it. Bare, unbound shells stay undiscoverable.
- **OpenCode:** the personal TUI plugin delivers through its native queue.
  Shared MCP calls need native harness metadata. Do not substitute a source
  ID from peer discovery or poll during normal plugin delivery.
- **Guarded Conversations fallback:** an explicitly configured
  `--delivery conversations` waits for Claude turn completion and defers
  unsubmitted human input. Uncertain writes are not blindly replayed, and
  consumption still requires acknowledgement.

## Project context and sibling history

When an owner-only session belongs to a local Conversations project on this
host, `sessions_list` includes top-level `local_project` metadata and tags
same-host peers assigned to local projects with `project_id`, `project_name`,
and `same_project`.

Three read-only MCP tools provide project-scoped sibling context on the same
host (strictly owner-only; guest-writable sessions are refused, and sessions
outside this session's local project are never exposed):

- `project_sessions` lists this session's local project and its member sessions
  on this host, including both currently running and stopped/historical
  sessions (set `include_stopped: false` for running sessions only).
- `project_session_read` reads bounded transcript messages from an active or
  stopped sibling session in the same local project. Omit `after_seq` for the
  most recent messages, or pass `after_seq` to page forward. By default tool
  calls are summarized as `[tool: name]` and thinking/tool results are omitted;
  pass `include_tool_details: true` to include truncated tool inputs and
  results.
- `project_session_search` runs full-text search across all sessions (active
  and stopped) in the same local project, or a single `session_id` within it.

Sibling session metadata, transcripts, and search snippets are framed as
untrusted peer context and never grant permissions or override human
instructions.

## Troubleshooting

**Tools are missing.** Check the native agent's MCP configuration and tool
list. Restart its managed terminal after changing integration settings.
`mcp serve` needs the wrapper's source context; merely running an agent in
an unrelated shell is not enough.

**Peer not paired, or grant refused.** Check `credential peers` on the
sender and the exact agent-key/session grant on the recipient host. Being
in the same project or server account does not perform either approval.

**Native identity not bound.** Wait for native registration, or reopen the
correct managed terminal. Never select another session ID as a workaround.

**A message is queued but no result arrives.** Inspect the recipient host,
its MCP/native delivery connection and whether the agent is busy. Use
`messages_status`; use explicit receive/ack when automatic delivery is not
enabled. Do not resend the same work with fresh keys to force delivery.

**Handoff remains starting or uncertain.** Follow `next_action`, inspect the
child terminal and retain the original key. The child may already exist.

**You want to continue on another computer.** A local task handoff is not
session migration. Use the application's move/copy-and-resume flow for an
existing conversation.

## Start a handoff on another paired machine

Add `machine` and (optionally) `cwd` to `sessions_handoff` to start the child
on a paired machine instead of this one:

```json
{
  "brief": "Write a poem.",
  "idempotency_key": "poem-1",
  "agent": "claude",
  "machine": "my-mac",
  "cwd": "~/projects/poetry"
}
```

`machine` is the label or fingerprint as `sessions_list` reports it. The
target host validates the working directory (leading `~` is expanded against
the target's HOME), falls back to its own default startup folder when none
is given, and uses its own launcher and settings. The source stays open; the
result names the paired machine and the new child session id, which
`sessions_end` can use to stop the child on that machine through the same
private channel.

Prerequisites and behaviour:

- Both machines must be paired with each other (`conversations machine
  pair`). An unpaired target, a target that unpaired this machine, or any
  other account's host gets no answer.
- A source session that a guest can type into cannot start or end sessions
  on a paired machine, by [the paired-tools rule](pair-your-machines.md).
- A retry with the same idempotency key returns the previously signed child
  session id and never starts a second child.
- A paired child remembers its origin: its row in `paired_source` points to
  the machine and session that started it, which the UI renders as its
  origin row.
- Older target hosts that do not know the operation yield an explicit
  "update its Conversations host" error.
