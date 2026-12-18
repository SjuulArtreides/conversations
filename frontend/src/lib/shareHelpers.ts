import {
  api,
  type KeyDirectoryUser,
  type PublishedBrowserKey,
} from "./api";
import {
  HostControlError,
  type AlreadyTrusted,
  type RemoteApprovalOff,
} from "./hostControl";
import { LOCAL_HOST_ID, localRequest } from "./localHost";
import type { AccessCredential } from "./privateChannel";

export const SHARE_EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

export type ShareAccessLevel = "read" | "write";

export function projectGrantScope(projectId: string): string {
  return `project:${projectId}`;
}

export function hostShareProblem(err: unknown): string {
  if (err instanceof HostControlError && err.code === "offline") {
    return "The host is offline. Try again once the host is running.";
  }
  return err instanceof Error ? err.message : String(err);
}

/** Set when the host refused because the signing passkey cannot approve browsers remotely. */
export function remoteApprovalOffOf(err: unknown): RemoteApprovalOff | null {
  return err instanceof HostControlError ? (err.remoteApprovalOff ?? null) : null;
}

/** Set when the host refused because the browser key is already trusted there. */
export function alreadyTrustedOf(err: unknown): AlreadyTrusted | null {
  return err instanceof HostControlError ? (err.alreadyTrusted ?? null) : null;
}

/**
 * What to do when the host says a key is already trusted. A label that names a
 * different email never counts as this person (a lying key directory must not
 * alias one person's key onto another), so only a matching label is acted on.
 */
export function classifyAlreadyTrusted(
  email: string,
  existing: AlreadyTrusted,
): "mismatch" | "has_access" | "offer" | "limited" | "info" {
  if (credentialEmail(existing.label) !== email.trim().toLowerCase()) {
    return "mismatch";
  }
  if (existing.hasGrants) return "has_access";
  if (existing.kind !== "agent") return "info";
  return existing.canAdd ? "offer" : "limited";
}

/** Why access cannot be added to a key the host approved for less. */
export function alreadyTrustedLimit(email: string): string {
  return `${email}'s browser was approved for less access on your host (for example read-only). Remove them in Host access, then share again to give them typing access.`;
}

export function alreadyTrustedMismatch(email: string, label: string): string {
  return `Warning: the key directory returned a key already trusted under ${label}. Verify the 6-word code directly with ${email} before trusting. To re-trust it as ${email}, remove it from Host access first.`;
}

/** The one local command that turns remote approvals on for a passkey. */
export function allowRemoteApprovalCommand(credId: string): string {
  const separator = credId.startsWith("-") ? "-- " : "";
  return `conversations passkey allow-remote-approval ${separator}${credId}`;
}

/** Extract the normalized email from an agent credential label (`alice@x.com` or `alice@x.com: Chrome`). */
export function credentialEmail(label: string): string {
  const trimmed = label.trim().toLowerCase();
  const colon = trimmed.indexOf(":");
  if (colon > 0) {
    const prefix = trimmed.slice(0, colon).trim();
    if (SHARE_EMAIL_RE.test(prefix)) return prefix;
  }
  return trimmed;
}

function isLoopbackHostname(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  return (
    lower === "localhost" ||
    lower === "::1" ||
    lower === "[::1]" ||
    lower === "127.0.0.1" ||
    /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(lower)
  );
}

/** Validate a hosted server URL reported by `/api/status` on the local host page.
 * Returns `null` when missing, malformed, or loopback so we never hand out an
 * unshareable `127.0.0.1` link. */
export function hostedShareOrigin(serverUrl?: string | null): string | null {
  const raw = serverUrl?.trim();
  if (!raw) return null;
  try {
    const parsed = new URL(raw);
    if (
      (parsed.protocol === "http:" || parsed.protocol === "https:") &&
      !isLoopbackHostname(parsed.hostname)
    ) {
      return parsed.origin;
    }
  } catch {
    // Ignore malformed server URLs.
  }
  return null;
}

export async function fetchKeyDirectory(
  hostId: string,
  isLocal: boolean,
  q: string,
): Promise<KeyDirectoryUser[]> {
  if (isLocal && hostId === LOCAL_HOST_ID) {
    const res = await localRequest<{ users: KeyDirectoryUser[] }>(
      `/api/users?q=${encodeURIComponent(q)}`,
    );
    return res.users;
  }
  return api.userKeyDirectory(q);
}

export function newestEs256Keys(
  keys: PublishedBrowserKey[],
): PublishedBrowserKey[] {
  return keys
    .filter((k) => k.alg === "es256")
    .slice()
    .sort((a, b) => b.created_at.localeCompare(a.created_at));
}

export function newestEd25519Keys(
  keys: PublishedBrowserKey[],
): PublishedBrowserKey[] {
  return keys
    .filter((k) => k.alg === "ed25519")
    .slice()
    .sort((a, b) => b.created_at.localeCompare(a.created_at));
}

export function hasScopedCap(
  cred: AccessCredential,
  scope: string,
  cap: "history.read" | "session.write",
): boolean {
  return cred.grants.some((g) => g.cap === cap && g.session === scope);
}

/** Strip control characters and clamp to `maxBytes` UTF-8 bytes without splitting a code point. */
export function sanitizeShareLabel(text: string, maxBytes: number): string {
  const cleaned = text.replace(/[\p{Cc}\p{Cf}]/gu, " ").trim();
  const encoder = new TextEncoder();
  let bytes = 0;
  let result = "";
  for (const ch of cleaned) {
    const len = encoder.encode(ch).length;
    if (bytes + len > maxBytes) break;
    bytes += len;
    result += ch;
  }
  return result.trim();
}

export function buildTrustLabel(
  email: string,
  browserLabel: string,
  existingAgentLabels: Set<string>,
): string {
  const cleanEmail = sanitizeShareLabel(email.toLowerCase(), 64);
  if (cleanEmail.length >= 1 && !existingAgentLabels.has(cleanEmail)) {
    return cleanEmail;
  }
  const cleanBrowser = sanitizeShareLabel(browserLabel, 64) || "Browser";
  return sanitizeShareLabel(`${cleanEmail}: ${cleanBrowser}`, 64) || "Colleague";
}

/** Build `/shared/project/<projectId>#host=<descriptor>&from=<email>&title=<title>`. */
export function buildSharedProjectLink(
  origin: string,
  projectId: string,
  descriptor: string,
  options: { from?: string | null; title?: string | null } = {},
): string {
  const url = new URL(
    `/shared/project/${encodeURIComponent(projectId)}`,
    origin,
  );
  const fragment = new URLSearchParams();
  fragment.set("host", descriptor);
  if (options.from?.trim()) fragment.set("from", options.from.trim());
  if (options.title?.trim()) fragment.set("title", options.title.trim());
  url.hash = fragment.toString();
  return url.href;
}
