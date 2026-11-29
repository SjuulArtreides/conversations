import { hostControl } from "./hostControl";
import {
  clearClosing,
  joinOrStartClose,
  markClosing,
  privateScope,
} from "./pendingClose";
import { listSessions, type SessionEntry } from "./privateChannel";
import type { QueryClient } from "@tanstack/react-query";

export const privateTerminalGenerationKey = (hostId: string, session: string) =>
  ["private-terminal-generation", hostId, session] as const;

const deadlineMs = 45_000;
const pollMs = 500;
const unconfirmed =
  "The stop could not be confirmed. Your session may still be running.";

export function endPrivateSession(
  client: QueryClient,
  host: string,
  visibleEntry: SessionEntry,
  reportError: (message: string) => void,
): Promise<void> {
  const id = visibleEntry.id;
  const scope = privateScope(host);
  return joinOrStartClose(scope, id, async () => {
    const active = ["private", host, "active-sessions"];
    const archive = ["private", host, "sessions"];
    let expired = false;
    let timer: ReturnType<typeof setTimeout>;
    const deadline = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        expired = true;
        reject(new Error(unconfirmed));
      }, deadlineMs);
    });
    markClosing(scope, id);
    async function stop() {
      await hostControl.endSession(id, host);
      while (!expired) {
        const running = await hostControl
          .privateRead(
            host,
            (channel) => listSessions(channel, { runningOnly: true }),
            { allowUnlock: false },
          )
          .catch(() => {
            throw new Error(unconfirmed);
          });
        if (expired || !running.some((s) => s.id === id && s.running)) return;
        await new Promise((resolve) => setTimeout(resolve, pollMs));
      }
    }
    try {
      await Promise.race([stop(), deadline]);
      // Cancel stale snapshots before publishing confirmation. Keep unrelated entries.
      void client.cancelQueries({ queryKey: active }, { revert: false });
      void client.cancelQueries({ queryKey: archive }, { revert: false });
      client.setQueryData<SessionEntry[]>(archive, (rows) =>
        rows?.map((s) => (s.id === id ? { ...s, running: false } : s)),
      );
      client.setQueryData<SessionEntry[]>(active, (rows) =>
        rows?.filter((s) => s.id !== id),
      );
      void client.invalidateQueries({ queryKey: ["private", host] });
    } catch (error) {
      void client.cancelQueries({ queryKey: active }, { revert: false });
      client.setQueryData<SessionEntry[]>(active, (rows) => {
        // With no active snapshot, the row still uses the entire archive.
        // Preserve that fallback and its other tabs.
        const fallback = client.getQueryData<SessionEntry[]>(archive);
        if (!rows && fallback?.some((s) => s.id === id && s.running))
          return rows;
        const entries = rows ?? fallback?.filter((s) => s.running) ?? [];
        return entries.some((s) => s.id === id && s.running)
          ? entries
          : [...entries.filter((s) => s.id !== id), visibleEntry];
      });
      const detail =
        error instanceof Error && error.message !== unconfirmed
          ? `${unconfirmed} ${error.message}`
          : unconfirmed;
      reportError(`${visibleEntry.title || id}: ${detail}`);
    } finally {
      clearTimeout(timer!);
      clearClosing(scope, id);
    }
  });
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
