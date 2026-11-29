import * as React from "react";

// Scopes for pending-close: "live-sessions" is the shared/remote tab bar; a
// private scope is `private:${hostId}` so one host's optimistic close never
// masks another host's running session in a shared cache.
const pending = new Map<string, Set<string>>();
// One in-flight close per (scope, id): a second request joins the first instead
// of starting a parallel one. The menu and the ✕ share a (host, session) entry.
const inflight = new Map<string, Promise<void>>();
const listeners = new Set<() => void>();
// Bumped on every change so React.useSyncExternalStore can detect new state.
let version = 0;

function notify(): void {
  version++;
  for (const listener of listeners) listener();
}

/** Mark `id` as closing in `scope` until the matching clearClosing call. */
export function markClosing(scope: string, id: string): void {
  let set = pending.get(scope);
  if (!set) {
    set = new Set();
    pending.set(scope, set);
  }
  if (set.has(id)) return;
  set.add(id);
  notify();
}

/** Drop `id` from `scope`; empties the per-scope set when the last id leaves. */
export function clearClosing(scope: string, id: string): void {
  const set = pending.get(scope);
  if (!set || !set.has(id)) return;
  set.delete(id);
  if (set.size === 0) pending.delete(scope);
  notify();
}

/** True if `id` is currently marked closing in `scope`. */
export function isClosing(scope: string, id: string): boolean {
  return pending.get(scope)?.has(id) ?? false;
}

/**
 * Filter entries whose id is still marked as closing in `scope`. Call from a
 * query's queryFn so an older in-flight fetch that lands after close started
 * cannot restore the tab the user just dismissed.
 */
export function filterClosing<T extends { id: string }>(
  scope: string,
  list: T[],
): T[] {
  const set = pending.get(scope);
  return set && set.size > 0 ? list.filter((item) => !set.has(item.id)) : list;
}

/** Scope name for a paired host's private-session caches. */
export function privateScope(hostId: string): string {
  return `private:${hostId}`;
}

/** Scope name for the shared/remote live-session tab bar. */
export const LIVE_SCOPE = "live-sessions";

const interruptedKey = "conversations.interrupted-session-close";

function rememberInterruptedClose(event: PageTransitionEvent) {
  if (event.persisted) return;
  try {
    sessionStorage.setItem(interruptedKey, "1");
  } catch {
    // Storage can be unavailable in private browsing.
  }
}

export function takeInterruptedClose(): boolean {
  try {
    const interrupted = sessionStorage.getItem(interruptedKey) !== null;
    sessionStorage.removeItem(interruptedKey);
    return interrupted;
  } catch {
    return false;
  }
}

/** A second caller shares the same operation and its single error notification. */
export function joinOrStartClose(
  scope: string,
  id: string,
  start: () => Promise<void>,
): Promise<void> {
  const target = `${scope}\x00${id}`;
  const existing = inflight.get(target);
  if (existing) return existing;
  window.addEventListener("pagehide", rememberInterruptedClose);
  const promise = start().finally(() => {
    inflight.delete(target);
    if (!inflight.size)
      window.removeEventListener("pagehide", rememberInterruptedClose);
  });
  inflight.set(target, promise);
  return promise;
}

/** Subscribe the tab row to changes across all its paired hosts. */
export function usePendingCloses() {
  React.useSyncExternalStore(subscribe, () => version);
  return isClosing;
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
