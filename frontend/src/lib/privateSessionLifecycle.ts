import { hostControl } from "./hostControl";
import { clearClosing, markClosing, privateScope } from "./pendingClose";
import { listSessions, type SessionEntry } from "./privateChannel";
import type { QueryClient } from "@tanstack/react-query";

export const privateTerminalGenerationKey = (hostId: string, session: string) =>
  ["private-terminal-generation", hostId, session] as const;

/** End a running private session and keep the tab bar in step with the host.
 *
 * Removes the session from this browser's active-sessions cache at once so the
 * tab disappears without waiting for the signed `session.end` round-trip, then
 * sends the signed end, and only clears the pending-close guard AFTER the
 * post-end invalidation settles — otherwise a refetch that lands while the
 * host is still reaping the agent process would return the session as
 * `running: true` and flicker the tab back. A failed end restores the cached
 * entry (so the session becomes visible again with the host's error on the
 * caller's toast) and clears the guard. */
export async function endPrivateSession(
  queryClient: QueryClient,
  hostId: string,
  sessionId: string,
): Promise<void> {
  const scope = privateScope(hostId);
  const activeKey = ["private", hostId, "active-sessions"] as const;
  markClosing(scope, sessionId);
  await queryClient.cancelQueries({ queryKey: activeKey });
  const previous = queryClient
    .getQueryData<SessionEntry[]>(activeKey)
    ?.find((session) => session.id === sessionId);
  queryClient.setQueryData<SessionEntry[]>(activeKey, (sessions) =>
    sessions?.filter((session) => session.id !== sessionId),
  );
  try {
    await hostControl.endSession(sessionId, hostId);
  } catch (error) {
    if (previous) {
      queryClient.setQueryData<SessionEntry[]>(activeKey, (sessions = []) =>
        sessions.some((session) => session.id === sessionId)
          ? sessions
          : [...sessions, previous],
      );
    }
    clearClosing(scope, sessionId);
    throw error;
  }
  try {
    await queryClient.invalidateQueries({ queryKey: ["private", hostId] });
  } finally {
    clearClosing(scope, sessionId);
  }
}

/** Never reopen until the host confirms the old terminal has stopped. */
export async function restartPrivateSession(hostId: string, session: string) {
  async function waitFor(running: boolean) {
    const deadline = Date.now() + 15_000;
    while (true) {
      const active = await hostControl.privateRead(hostId, (channel) =>
        listSessions(channel, { runningOnly: true }),
      );
      if (
        active.some((entry) => entry.id === session && entry.running) ===
        running
      )
        return;
      if (Date.now() >= deadline)
        throw new Error(
          `The host has not confirmed the session ${running ? "restarted" : "stopped"}. Check the host before trying again.`,
        );
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
  }
  await hostControl.endSession(session, hostId);
  await waitFor(false);
  await hostControl.reopenSession(session, hostId);
  await waitFor(true);
}
