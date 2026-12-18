import * as React from "react";
import {
  parseDescriptor,
  pinIsConsistent,
  type PinnedHost,
} from "./hostStatements";
import { clearHostNetwork } from "./hostNetwork";
import { pairedHost, usePairedHosts } from "./hostPairing";

/**
 * Colleagues' hosts pinned by opening a share link. Stored separately from
 * `conversations.hosts` (`hostPairing.ts`) so accepting a teammate's share
 * never adds their laptop to your personal host list or switches your active
 * host away from your own machine.
 */

const STORAGE_KEY = "conversations.shared-hosts";
const HOST_ID = /^[A-Za-z0-9_-]{43}$/;

export interface SharedHost extends PinnedHost {
  label: string;
  ownerEmail?: string;
  /** Default "browser-key" for direct browser-key shares; "passkey" only for legacy invites. */
  authMode?: "browser-key" | "passkey";
  addedAt: number;
}

const EMPTY: SharedHost[] = [];
const listeners = new Set<() => void>();
let cached: { raw: string | null; hosts: SharedHost[] } | null = null;

function read(): SharedHost[] {
  const raw = localStorage.getItem(STORAGE_KEY);
  if (cached && cached.raw === raw) return cached.hosts;
  let hosts: SharedHost[];
  try {
    const parsed = JSON.parse(raw ?? "[]") as unknown;
    hosts = Array.isArray(parsed)
      ? parsed.filter(
          (h): h is SharedHost =>
            typeof h?.id === "string" &&
            HOST_ID.test(h.id) &&
            typeof h.key === "string" &&
            typeof h.label === "string",
        )
      : EMPTY;
  } catch {
    hosts = EMPTY;
  }
  cached = { raw, hosts };
  return hosts;
}

function write(hosts: SharedHost[]) {
  localStorage.setItem(STORAGE_KEY, JSON.stringify(hosts));
  listeners.forEach((l) => l());
}

export function sharedHosts(): SharedHost[] {
  return read();
}

export function sharedHost(id: string): SharedHost | null {
  return read().find((h) => h.id === id) ?? null;
}

export async function saveSharedHost(
  descriptor: string,
  options: {
    label?: string | null;
    ownerEmail?: string | null;
    authMode?: "browser-key" | "passkey";
  } = {},
): Promise<SharedHost> {
  const pinned = await parseDescriptor(descriptor);
  const existing = sharedHost(pinned.id);
  // Preserve existing owner metadata and authMode on repeat visits so an
  // untrusted URL fragment cannot spoof the label or downgrade passkey mode.
  const ownerEmail = existing?.ownerEmail ?? (options.ownerEmail?.trim() || undefined);
  const fallbackLabel = ownerEmail ? `${ownerEmail}'s host` : "Shared host";
  const label = (
    existing?.label ||
    options.label?.trim() ||
    fallbackLabel
  ).slice(0, 64);
  const next: SharedHost = {
    ...pinned,
    label,
    ...(ownerEmail ? { ownerEmail } : {}),
    authMode: existing?.authMode ?? options.authMode ?? "browser-key",
    addedAt: existing?.addedAt ?? Date.now(),
  };
  const rest = read().filter((h) => h.id !== next.id);
  write([...rest, next]);
  return next;
}

export function setSharedHostAuthMode(
  id: string,
  authMode: "browser-key" | "passkey",
) {
  const hosts = read();
  if (!hosts.some((h) => h.id === id)) return;
  write(hosts.map((h) => (h.id === id ? { ...h, authMode } : h)));
}

export function removeSharedHost(id: string) {
  if (!pairedHost(id)) clearHostNetwork(id);
  const hosts = read().filter((h) => h.id !== id);
  write(hosts);
}

export const sharedPinIsIntact = (host: SharedHost) => pinIsConsistent(host);

function subscribe(listener: () => void) {
  listeners.add(listener);
  window.addEventListener("storage", listener);
  return () => {
    listeners.delete(listener);
    window.removeEventListener("storage", listener);
  };
}

export function useSharedHosts(): SharedHost[] {
  return React.useSyncExternalStore(subscribe, read, () => EMPTY);
}

/** A colleague's host: saved from a share link and not one of your paired hosts. */
export function useIsGuestHost(): (id: string) => boolean {
  const { hosts: paired } = usePairedHosts();
  const shared = useSharedHosts();
  return (id: string) =>
    !paired.some((h) => h.id === id) && shared.some((h) => h.id === id);
}

