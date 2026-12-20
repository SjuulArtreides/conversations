# Migrate an existing host

Use this checklist when you replace the legacy `arrakis-conversations` CLI or
switch a host to a different Conversations server. Keep the existing runtime
directory to preserve the host identity, local history, and browser approvals.

Complete the checklist on each machine that runs a host. For a remote workspace,
such as Coder, run the host commands in that workspace.

Published history stays on the server that received it. This checklist
preserves the history in the local runtime directory.

## Find the current host

1. Find the process and note how it starts, such as a cmux pane, a tmux pane,
   or a service.
2. Record its server URL and runtime directory. Check its `--runtime-dir` option,
   its `CONVERSATIONS_HOST_DIR` environment variable, and its startup settings.
   The host prints the path on its `Runtime:` line at startup.
3. Use your existing CLI to check the sessions attached to that runtime.
   Record the session IDs or cmux workspaces that you expect to see after the
   restart. If your CLI provides `credential identity`, record the host identity.

## Install and sign in

1. Install the public `conversations` executable for the machine's platform.
   Verify the archive with its checksum. See
   [Install the CLI from a release](../README.md#install-the-cli-from-a-release).
2. Run `conversations --version`. If you already use the public CLI,
   `conversations self-update` can install a newer release.
3. Set `server` to your intended Conversations URL. Replace the example URL
   in this command.

   ```sh
   server=https://conversations.example.com
   conversations --server "$server" login
   ```

4. Enter your Conversations email and password when the CLI prompts.
   Choose the intended server as the default. If login offers to start host
   mode, choose **No** and use your existing host launcher below. If your
   browser uses Google sign-in, sign in separately in the browser. If you have
   no password yet, set one there first under **Settings** → **Host access** →
   **CLI password**.
5. Check shell profiles, terminal launchers, and service settings for
   `CONVERSATIONS_SERVER`. Update any old URL because that variable takes
   precedence over the saved default.

## Restart and verify

1. Stop the host process you identified. Leave the existing terminal sessions
   and runtime directory in place.
2. Start the new CLI with the intended server and the same runtime directory.
   Use the existing host pane or service. Keep any host options you still need,
   such as `--backend cmux`. Set `runtime` to the recorded path.

   ```sh
   conversations --server "$server" host --runtime-dir "$runtime"
   ```

3. From another shell on that machine, set `server` and `runtime` to the same
   values. Check that the host responds and that its previous sessions reconnect.

   ```sh
   conversations --server "$server" host status --runtime-dir "$runtime"
   conversations --server "$server" credential --runtime-dir "$runtime" identity
   ```

4. Update any saved cmux, tmux, or service startup command. Use the same binary,
   server, and runtime directory. If you already use automatic cmux wrapping,
   refresh the installed launcher and reload cmux settings.

   ```sh
   conversations --server "$server" host install-cmux --runtime-dir "$runtime" --enable
   cmux reload-config
   ```

   Check that new wrappers use the same runtime directory.
5. If you use the Conversations MCP, update any config that calls the old
   executable or uses the old server. Keep the existing harness and delivery
   options. See [agent handoffs and messaging](agent-handoffs-and-messaging.md).
   Reload the integration or open a new managed agent to apply the change.
   Verify that the agent can list Conversations sessions.

## Verify the browser

1. Sign in to the intended server from the browser profile you use.
2. In **Settings → Host access**, select the existing host or connect it.
   Follow [the browser onboarding guide](trust-onboarding.md).
3. If the browser needs approval, publish its fingerprint. Compare the full
   fingerprint on the host with the fingerprint shown directly in that browser.
   If they match, approve the key on the host.
4. Check that the host shows **Online** and that the browser shows **Ready to
   use**. Open an existing private session to verify access.

If the server hostname changes and you use a passkey, enroll a new passkey for
that hostname. See [browser troubleshooting](trust-onboarding.md#troubleshooting).
