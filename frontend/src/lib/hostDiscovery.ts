import { loadBrowserKey } from "./hostAuth";
import { hostRtcConfig } from "./hostNetwork";
import {
  hostWasForgotten,
  isPinned,
  pairedHost,
  pairHost,
  type PairedHost,
} from "./hostPairing";
import {
  DESCRIPTOR_PREFIX,
  parseDescriptor,
  verifyStatement,
  type PinnedHost,
} from "./hostStatements";
import { openPrivateChannel, PrivateChannelError } from "./privateChannel";

interface AttachedHost {
  id: string;
  key: string;
  card?: unknown;
}

async function attachedHosts(): Promise<AttachedHost[]> {
  const response = await fetch("/api/host-relay");
  if (!response.ok) return [];
  const body = (await response.json().catch(() => null)) as {
    hosts?: unknown;
  } | null;
  if (!Array.isArray(body?.hosts)) return [];
  return body.hosts.filter(
    (host): host is AttachedHost =>
      typeof host?.id === "string" && typeof host?.key === "string",
  );
}

async function verifiedLabel(host: PinnedHost, card: unknown): Promise<string> {
  if (card) {
    try {
      const { payload } = await verifyStatement(host, card, 1024);
      if (payload.typ === "machine_card" && typeof payload.label === "string")
        return payload.label;
    } catch {
      // The relay can omit or corrupt a card. Pairing still uses the host's
      // proof that it accepted the browser key.
    }
  }
  return "My machine";
}

/**
 * Connect one newly available machine that approved this browser's key.
 * The server only says which machines the account attached; a machine is
 * paired only after it opens a private channel for this exact key, answering
 * with a statement signed by the key whose hash is its id.
 */
export async function connectApprovedHost(): Promise<PairedHost | null> {
  const key = await loadBrowserKey();
  for (const candidate of await attachedHosts()) {
    const existing = pairedHost(candidate.id);
    if ((existing && isPinned(existing)) || hostWasForgotten(candidate.id))
      continue;
    const descriptor = DESCRIPTOR_PREFIX + candidate.key;
    let host;
    try {
      host = await parseDescriptor(descriptor);
    } catch {
      continue;
    }
    if (host.id !== candidate.id) continue;
    const config = hostRtcConfig(host.id);
    try {
      const channel = await openPrivateChannel({
        host,
        key,
        dlg: null,
        iceServers: config.iceServers,
        relayOnly: config.iceTransportPolicy === "relay",
      });
      channel.close();
    } catch (error) {
      if (error instanceof PrivateChannelError) continue;
      throw error;
    }
    const label = existing?.label ?? (await verifiedLabel(host, candidate.card));
    const paired = await pairHost(descriptor, label, "browser-key", {
      discovered: true,
    });
    if (paired) return paired;
  }
  return null;
}
