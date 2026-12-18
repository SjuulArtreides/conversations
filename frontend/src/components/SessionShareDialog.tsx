import * as React from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { Visibility } from "@/lib/types";
import {
  api,
  type KeyDirectoryUser,
  type PublishedBrowserKey,
} from "@/lib/api";
import {
  hostControl,
  HostControlError,
  type PublicationState,
  type RemoteApprovalOff,
  type PublicationStatus,
} from "@/lib/hostControl";
import type { AccessCredential } from "@/lib/privateChannel";
import { useAuth } from "@/lib/useAuth";
import { usePairedHosts } from "@/lib/hostPairing";
import { useDebounce } from "@/lib/useDebounce";
import { shareCode } from "@/lib/pairCode";
import { LOCAL_HOST_ID, localRequest, useLocalHost } from "@/lib/localHost";
import { DESCRIPTOR_PREFIX, parseDescriptor } from "@/lib/hostStatements";
import {
  alreadyTrustedLimit,
  alreadyTrustedOf,
  classifyAlreadyTrusted,
  credentialEmail,
  hasScopedCap,
  remoteApprovalOffOf,
} from "@/lib/shareHelpers";
import { buildSharedLink } from "@/routes/SharedSession";
import { HostSharing } from "./HostSharing";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { RadioGroup, RadioGroupItem } from "./ui/radio-group";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { EmailAutocomplete } from "./EmailAutocomplete";
import { RemoteApprovalNotice } from "./RemoteApprovalNotice";
import { AlreadyTrustedNotice } from "./AlreadyTrustedNotice";
import { AliasMismatchNotice } from "./AliasMismatchNotice";

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

const STATE_LABEL: Record<PublicationState, string> = {
  private: "Private",
  syncing: "Syncing",
  shared: "Shared",
  deletion_pending: "Deletion pending",
  error: "Error",
};

type AccessLevel = "read" | "write";

function hostProblem(err: unknown): string {
  if (err instanceof HostControlError && err.code === "offline") {
    return "The host is offline. The published copy stays as it is until the host is back.";
  }
  return err instanceof Error ? err.message : String(err);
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
function hostedShareOrigin(serverUrl?: string | null): string | null {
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

async function fetchKeyDirectory(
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

function newestEs256Keys(keys: PublishedBrowserKey[]): PublishedBrowserKey[] {
  return keys
    .filter((k) => k.alg === "es256")
    .slice()
    .sort((a, b) => b.created_at.localeCompare(a.created_at));
}

/** Colleague (`Kind::Agent`) grants are always scoped to an explicit session ID. */
function hasSessionCap(
  cred: AccessCredential,
  sessionId: string,
  cap: "history.read" | "session.write",
): boolean {
  return cred.grants.some((g) => g.cap === cap && g.session === sessionId);
}

/** Owner access is identified by the target host's labels and grants. */
function ownerBrowserAccess(
  credentials: AccessCredential[],
  email: string,
  sessionId: string,
): AccessLevel | "trusted" | null {
  let access: AccessLevel | "trusted" | null = null;
  for (const credential of credentials) {
    if (
      credential.kind !== "owner" ||
      credential.alg !== "es256" ||
      credential.revoked ||
      credentialEmail(credential.label) !== email
    ) {
      continue;
    }
    access ??= "trusted";
    if (
      hasScopedCap(credential, "*", "history.read") ||
      hasSessionCap(credential, sessionId, "history.read")
    ) {
      if (
        hasScopedCap(credential, "*", "session.write") ||
        hasSessionCap(credential, sessionId, "session.write")
      ) {
        return "write";
      }
      access = "read";
    }
  }
  return access;
}

/** Strip control characters and clamp to `maxBytes` UTF-8 bytes without splitting a code point. */
function sanitizeLabel(text: string, maxBytes: number): string {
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

function buildTrustLabel(
  email: string,
  browserLabel: string,
  existingAgentLabels: Set<string>,
): string {
  const cleanEmail = sanitizeLabel(email.toLowerCase(), 64);
  if (cleanEmail.length >= 1 && !existingAgentLabels.has(cleanEmail)) {
    return cleanEmail;
  }
  const cleanBrowser = sanitizeLabel(browserLabel, 64) || "Browser";
  return sanitizeLabel(`${cleanEmail}: ${cleanBrowser}`, 64) || "Colleague";
}

interface SessionShareDialogProps {
  /** The paired host that holds the session; it alone publishes and grants. */
  hostId: string;
  sessionId: string;
  title: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Expand the optional offline server copy controls immediately (used when
   * opened from an already-published `/sessions/:id` page). */
  defaultOfflineExpanded?: boolean;
}

/**
 * Unified Share dialog for a session on a paired (or local) host.
 *
 * Primary path: private host-to-browser sharing using each colleague's
 * published ES256 browser public key (`Kind::Agent`, scoped to named sessions).
 * First time sharing with a colleague compares one 6-word safety code and
 * approves with 1 click (local) or 1 Touch ID tap (remote); subsequent shares
 * with that colleague are 1 click via `grant.add` with zero codes or Touch ID.
 *
 * Secondary path: optional "Offline server copy (read-only)" that publishes
 * a read-only copy to the central server for offline reading.
 */
export function SessionShareDialog({
  hostId,
  sessionId,
  title,
  open,
  onOpenChange,
  defaultOfflineExpanded = false,
}: SessionShareDialogProps) {
  const { user } = useAuth();
  const queryClient = useQueryClient();
  const local = useLocalHost();
  const pairedKey = usePairedHosts().hosts.find((h) => h.id === hostId)?.key;

  // Private host-to-browser sharing state.
  const [searchQuery, setSearchQuery] = React.useState("");
  const [searchOpen, setSearchOpen] = React.useState(false);
  const searchContainerRef = React.useRef<HTMLDivElement | null>(null);
  const debouncedSearch = useDebounce(searchQuery, 200);
  const [draftPeople, setDraftPeople] = React.useState<string[]>([]);
  const [directoryByEmail, setDirectoryByEmail] = React.useState<
    Record<string, KeyDirectoryUser | null>
  >({});
  const [loadingEmail, setLoadingEmail] = React.useState<
    Record<string, boolean>
  >({});
  const [lookupErrorByEmail, setLookupErrorByEmail] = React.useState<
    Record<string, string | null>
  >({});
  const [selectedKeyByEmail, setSelectedKeyByEmail] = React.useState<
    Record<string, string>
  >({});
  const [draftLevelByEmail, setDraftLevelByEmail] = React.useState<
    Record<string, AccessLevel>
  >({});
  const [confirmedByKid, setConfirmedByKid] = React.useState<
    Record<string, boolean>
  >({});
  const [codesByKid, setCodesByKid] = React.useState<Record<string, string>>(
    {},
  );
  const [trustingEmail, setTrustingEmail] = React.useState<string | null>(null);
  const [updatingKid, setUpdatingKid] = React.useState<string | null>(null);
  const [trustAnotherFor, setTrustAnotherFor] = React.useState<
    Record<string, boolean>
  >({});
  const [linkCopied, setLinkCopied] = React.useState(false);

  // Optional offline server copy (publication) state.
  const [offlineExpanded, setOfflineExpanded] = React.useState(
    defaultOfflineExpanded,
  );
  const [visibility, setVisibility] = React.useState<Visibility>("restricted");
  const [offlineEmails, setOfflineEmails] = React.useState<string[]>([]);
  const [status, setStatus] = React.useState<PublicationStatus | null>(null);
  const [busy, setBusy] = React.useState(false);

  // Shared feedback inside the dialog (visible while modal is open).
  const [problem, setProblem] = React.useState<string | null>(null);
  const [alreadyTrusted, setAlreadyTrusted] = React.useState<{
    email: string;
    kid: string;
    label: string;
    level: AccessLevel;
    canGive: boolean;
    limited: boolean;
  } | null>(null);
  const [aliasMismatch, setAliasMismatch] = React.useState<{
    email: string;
    kid: string;
    label: string;
  } | null>(null);
  const [remoteApproval, setRemoteApproval] = React.useState<{
    off: RemoteApprovalOff;
    retry: () => void;
  } | null>(null);
  const [notice, setNote] = React.useState<string | null>(null);

  // Monotonic generation counters to prevent stale async completions across
  // reopens, session/host switches, or repeated lookups.
  const dialogGen = React.useRef(0);
  const readingStatus = React.useRef(0);
  const lookupGenByEmail = React.useRef<Record<string, number>>({});

  // On LOCAL_HOST_ID, read the host descriptor and hosted server URL from `/api/status`.
  const localStatus = useQuery({
    queryKey: ["local-host-share-status"],
    queryFn: async () => {
      const res = await localRequest<{ descriptor: string; server?: string }>(
        "/api/status",
      );
      const parsed = await parseDescriptor(res.descriptor);
      return {
        descriptor: res.descriptor,
        key: parsed.key,
        server: res.server ?? null,
      };
    },
    enabled:
      open && hostId === LOCAL_HOST_ID && local.local && local.authenticated,
    retry: false,
  });

  const myHostKey = hostId === LOCAL_HOST_ID ? localStatus.data?.key : pairedKey;
  const myHostDescriptor =
    hostId === LOCAL_HOST_ID
      ? (localStatus.data?.descriptor ?? null)
      : pairedKey
        ? DESCRIPTOR_PREFIX + pairedKey
        : null;
  const shareOrigin =
    hostId === LOCAL_HOST_ID
      ? hostedShareOrigin(localStatus.data?.server)
      : window.location.origin;

  const access = useQuery({
    queryKey: ["host-access", hostId],
    queryFn: () => hostControl.listAccess(hostId),
    enabled: open,
    retry: false,
    staleTime: 30_000,
  });

  const searchResults = useQuery({
    queryKey: ["share-key-directory", hostId, local.local, debouncedSearch],
    queryFn: () =>
      fetchKeyDirectory(hostId, local.local, debouncedSearch.trim()),
    enabled: open && debouncedSearch.trim().length > 0,
    retry: false,
  });

  const readStatus = React.useCallback(async () => {
    const read = (readingStatus.current += 1);
    try {
      const next = await hostControl.publicationStatus(hostId, sessionId);
      if (read !== readingStatus.current) return;
      setStatus(next);
      if (next.state !== "private") {
        setOfflineExpanded(true);
      }
      setVisibility(next.audience?.visibility ?? "restricted");
      setOfflineEmails(
        next.audience?.visibility === "restricted" ? next.audience.emails : [],
      );
    } catch (err) {
      if (read === readingStatus.current) setProblem(hostProblem(err));
    }
  }, [hostId, sessionId]);

  // Reset per-open state whenever the dialog opens or switches host/session.
  React.useEffect(() => {
    if (!open) return;
    dialogGen.current += 1;
    lookupGenByEmail.current = {};
    setSearchQuery("");
    setSearchOpen(false);
    setDraftPeople([]);
    setDirectoryByEmail({});
    setLoadingEmail({});
    setLookupErrorByEmail({});
    setSelectedKeyByEmail({});
    setDraftLevelByEmail({});
    setConfirmedByKid({});
    setCodesByKid({});
    setTrustingEmail(null);
    setUpdatingKid(null);
    setTrustAnotherFor({});
    setRemoteApproval(null);
    setAlreadyTrusted(null);
    setAliasMismatch(null);
    setLinkCopied(false);
    setOfflineExpanded(defaultOfflineExpanded);
    setStatus(null);
    setBusy(false);
    setVisibility("restricted");
    setOfflineEmails([]);
    setProblem(null);
    setNote(null);
    void readStatus();
    return () => {
      dialogGen.current += 1;
      readingStatus.current += 1;
    };
  }, [open, readStatus, defaultOfflineExpanded]);

  // Close the teammate search dropdown on outside pointer clicks.
  React.useEffect(() => {
    if (!searchOpen) return;
    const handlePointerDown = (event: MouseEvent) => {
      if (
        searchContainerRef.current &&
        !searchContainerRef.current.contains(event.target as Node)
      ) {
        setSearchOpen(false);
      }
    };
    document.addEventListener("mousedown", handlePointerDown);
    return () => document.removeEventListener("mousedown", handlePointerDown);
  }, [searchOpen]);

  React.useEffect(() => {
    if (!linkCopied) return;
    const timer = setTimeout(() => setLinkCopied(false), 2500);
    return () => clearTimeout(timer);
  }, [linkCopied]);

  const allEnrolledByKid = React.useMemo(
    () => new Map((access.data ?? []).map((c) => [c.kid, c])),
    [access.data],
  );

  const activeAgentCreds = React.useMemo(
    () =>
      (access.data ?? []).filter((c) => c.kind === "agent" && !c.revoked),
    [access.data],
  );

  const existingAgentLabels = React.useMemo(
    () => new Set(activeAgentCreds.map((c) => c.label.trim().toLowerCase())),
    [activeAgentCreds],
  );

  // Emails that already hold a read or write grant on THIS session.
  const grantedEmails = React.useMemo(() => {
    const seen = new Set<string>();
    const list: string[] = [];
    for (const cred of activeAgentCreds) {
      if (
        hasSessionCap(cred, sessionId, "history.read") ||
        hasSessionCap(cred, sessionId, "session.write")
      ) {
        const email = credentialEmail(cred.label);
        if (email && !seen.has(email)) {
          seen.add(email);
          list.push(email);
        }
      }
    }
    return list;
  }, [activeAgentCreds, sessionId]);

  const peopleList = React.useMemo(() => {
    const ordered: string[] = [];
    const seen = new Set<string>();
    for (const email of draftPeople) {
      if (!seen.has(email)) {
        seen.add(email);
        ordered.push(email);
      }
    }
    for (const email of grantedEmails) {
      if (!seen.has(email)) {
        seen.add(email);
        ordered.push(email);
      }
    }
    return ordered;
  }, [draftPeople, grantedEmails]);

  const lookupPersonKeys = React.useCallback(
    async (email: string) => {
      const normalized = email.trim().toLowerCase();
      const openCycle = dialogGen.current;
      const callGen = (lookupGenByEmail.current[normalized] ?? 0) + 1;
      lookupGenByEmail.current[normalized] = callGen;
      setLoadingEmail((prev) => ({ ...prev, [normalized]: true }));
      setLookupErrorByEmail((prev) => ({ ...prev, [normalized]: null }));
      try {
        const users = await fetchKeyDirectory(hostId, local.local, normalized);
        if (
          dialogGen.current !== openCycle ||
          lookupGenByEmail.current[normalized] !== callGen
        ) {
          return;
        }
        const exact =
          users.find((u) => u.email.trim().toLowerCase() === normalized) ??
          null;
        setDirectoryByEmail((prev) => ({ ...prev, [normalized]: exact }));
      } catch (err) {
        if (
          dialogGen.current !== openCycle ||
          lookupGenByEmail.current[normalized] !== callGen
        ) {
          return;
        }
        setLookupErrorByEmail((prev) => ({
          ...prev,
          [normalized]: hostProblem(err),
        }));
      } finally {
        if (
          dialogGen.current === openCycle &&
          lookupGenByEmail.current[normalized] === callGen
        ) {
          setLoadingEmail((prev) => ({ ...prev, [normalized]: false }));
        }
      }
    },
    [hostId, local.local],
  );

  const addPerson = (email: string, directoryEntry?: KeyDirectoryUser) => {
    const normalized = email.trim().toLowerCase();
    if (!normalized) return;
    setProblem(null);
    setNote(null);
    setSearchQuery("");
    setSearchOpen(false);
    setDraftPeople((prev) =>
      prev.includes(normalized) ? prev : [normalized, ...prev],
    );
    if (directoryEntry) {
      setDirectoryByEmail((prev) => ({
        ...prev,
        [normalized]: directoryEntry,
      }));
      setLookupErrorByEmail((prev) => ({ ...prev, [normalized]: null }));
    } else if (!(normalized in directoryByEmail)) {
      void lookupPersonKeys(normalized);
    }
  };

  const dismissDraft = (email: string) => {
    setDraftPeople((prev) => prev.filter((e) => e !== email));
    setTrustAnotherFor((prev) => {
      const next = { ...prev };
      delete next[email];
      return next;
    });
  };

  const openTrustAnother = (email: string) => {
    setTrustAnotherFor((prev) => ({ ...prev, [email]: true }));
    void lookupPersonKeys(email);
  };

  const matchedAgentCreds = React.useCallback(
    (email: string): AccessCredential[] => {
      const normalized = email.trim().toLowerCase();
      // Match ONLY against the host-owned credential label, never against
      // untrusted directory entries: a malicious key directory must not be
      // able to alias another trusted colleague's key onto this email and
      // skip the safety-code comparison.
      return activeAgentCreds.filter(
        (cred) => credentialEmail(cred.label) === normalized,
      );
    },
    [activeAgentCreds],
  );

  // Derive 6-word safety codes for any visible published ES256 keys.
  const keysNeedingCodes = React.useMemo(() => {
    const keys: PublishedBrowserKey[] = [];
    const seen = new Set<string>();
    for (const email of peopleList) {
      const entry = directoryByEmail[email];
      if (!entry) continue;
      for (const key of newestEs256Keys(entry.keys)) {
        if (!allEnrolledByKid.has(key.kid) && !seen.has(key.kid)) {
          seen.add(key.kid);
          keys.push(key);
        }
      }
    }
    return keys;
  }, [peopleList, directoryByEmail, allEnrolledByKid]);

  React.useEffect(() => {
    setCodesByKid({});
    if (!myHostKey || keysNeedingCodes.length === 0) {
      return;
    }
    let stopped = false;
    void (async () => {
      const next: Record<string, string> = {};
      for (const key of keysNeedingCodes) {
        try {
          next[key.kid] = await shareCode(myHostKey, key.public_key);
        } catch {
          // Skip malformed keys; Trust stays disabled without a code.
        }
      }
      if (!stopped) setCodesByKid(next);
    })();
    return () => {
      stopped = true;
    };
  }, [myHostKey, keysNeedingCodes]);

  const anyPrivateBusy = updatingKid !== null || trustingEmail !== null;

  const grantExistingKey = async (
    email: string,
    kid: string,
    level: AccessLevel,
  ) => {
    if (anyPrivateBusy) return;
    const openCycle = dialogGen.current;
    setUpdatingKid(kid);
    setProblem(null);
    setNote(null);
    const caps =
      level === "write" ? ["history.read", "session.write"] : ["history.read"];
    try {
      await hostControl.addGrant(sessionId, kid, caps, hostId);
      await queryClient.invalidateQueries({
        queryKey: ["host-access", hostId],
      });
      if (dialogGen.current !== openCycle) return;
      setDraftPeople((prev) => prev.filter((e) => e !== email));
      setNote(
        level === "write"
          ? `${email} can now read and type into this session.`
          : `${email} can now read this session privately.`,
      );
    } catch (err) {
      if (dialogGen.current === openCycle) setProblem(hostProblem(err));
    } finally {
      if (dialogGen.current === openCycle) setUpdatingKid(null);
    }
  };

  const changeSessionLevel = async (
    email: string,
    cred: AccessCredential,
    target: AccessLevel,
  ) => {
    if (anyPrivateBusy) return;
    const currentlyWrite = hasSessionCap(cred, sessionId, "session.write");
    const currentlyRead = hasSessionCap(cred, sessionId, "history.read");
    if (target === "write" && currentlyWrite && currentlyRead) return;
    if (target === "read" && !currentlyWrite && currentlyRead) return;
    const openCycle = dialogGen.current;
    setUpdatingKid(cred.kid);
    setProblem(null);
    setNote(null);
    try {
      if (target === "write") {
        await hostControl.addGrant(
          sessionId,
          cred.kid,
          ["history.read", "session.write"],
          hostId,
        );
        if (dialogGen.current === openCycle) {
          setNote(`${email} can now type into this session.`);
        }
      } else {
        if (!currentlyRead) {
          await hostControl.addGrant(
            sessionId,
            cred.kid,
            ["history.read"],
            hostId,
          );
        }
        if (currentlyWrite) {
          await hostControl.removeGrant(
            sessionId,
            cred.kid,
            ["session.write"],
            hostId,
          );
        }
        if (dialogGen.current === openCycle) {
          setNote(`${email} is now private read-only on this session.`);
        }
      }
      await queryClient.invalidateQueries({
        queryKey: ["host-access", hostId],
      });
    } catch (err) {
      if (dialogGen.current === openCycle) setProblem(hostProblem(err));
    } finally {
      if (dialogGen.current === openCycle) setUpdatingKid(null);
    }
  };

  const removeSessionAccess = async (email: string, cred: AccessCredential) => {
    if (anyPrivateBusy) return;
    const caps: string[] = [];
    if (hasSessionCap(cred, sessionId, "history.read")) {
      caps.push("history.read");
    }
    if (hasSessionCap(cred, sessionId, "session.write")) {
      caps.push("session.write");
    }
    if (caps.length === 0) return;
    const openCycle = dialogGen.current;
    setUpdatingKid(cred.kid);
    setProblem(null);
    setNote(null);
    try {
      await hostControl.removeGrant(sessionId, cred.kid, caps, hostId);
      await queryClient.invalidateQueries({
        queryKey: ["host-access", hostId],
      });
      if (dialogGen.current === openCycle) {
        setNote(`Removed ${email}’s private access to this session.`);
      }
    } catch (err) {
      if (dialogGen.current === openCycle) setProblem(hostProblem(err));
    } finally {
      if (dialogGen.current === openCycle) setUpdatingKid(null);
    }
  };

  const trustAndAllow = async (
    email: string,
    key: PublishedBrowserKey,
    level: AccessLevel,
  ) => {
    if (
      anyPrivateBusy ||
      !myHostKey ||
      !codesByKid[key.kid] ||
      !confirmedByKid[key.kid]
    ) {
      return;
    }
    const openCycle = dialogGen.current;
    setTrustingEmail(email);
    setProblem(null);
    setNote(null);
    setRemoteApproval(null);
    setAlreadyTrusted(null);
    setAliasMismatch(null);
    const grants =
      level === "write"
        ? [`history.read:${sessionId}`, `session.write:${sessionId}`]
        : [`history.read:${sessionId}`, "ceiling:session.write"];
    const label = buildTrustLabel(email, key.label, existingAgentLabels);
    try {
      await hostControl.trustPublishedBrowser(hostId, {
        kid: key.kid,
        public_key: key.public_key,
        label,
        kind: "agent",
        compared: true,
        grants,
      });
      await queryClient.invalidateQueries({
        queryKey: ["host-access", hostId],
      });
      if (dialogGen.current !== openCycle) return;
      setDraftPeople((prev) => prev.filter((e) => e !== email));
      setConfirmedByKid((prev) => {
        const next = { ...prev };
        delete next[key.kid];
        return next;
      });
      setTrustAnotherFor((prev) => {
        const next = { ...prev };
        delete next[email];
        return next;
      });
      setNote(
        level === "write"
          ? `Trusted ${email} and allowed typing on this session.`
          : `Trusted ${email} for private read access on this session.`,
      );
    } catch (err) {
      const existing = alreadyTrustedOf(err);
      const off = remoteApprovalOffOf(err);
      if (existing) {
        // Show the person in the access list if they are already there.
        await queryClient
          .invalidateQueries({ queryKey: ["host-access", hostId] })
          .catch(() => undefined);
        if (dialogGen.current !== openCycle) return;
        const outcome = classifyAlreadyTrusted(email, existing);
        if (outcome === "has_access") {
          setDraftPeople((prev) => prev.filter((e) => e !== email));
          setNote(
            `${email} already has access to this session (${level === "write" ? "can type" : "private read"}).`,
          );
        } else if (outcome === "mismatch") {
          setAliasMismatch({ email, kid: key.kid, label: existing.label });
        } else {
          setAlreadyTrusted({
            email,
            kid: key.kid,
            label: existing.label,
            level,
            canGive: outcome === "offer",
            limited: outcome === "limited",
          });
        }
        return;
      }
      if (dialogGen.current !== openCycle) return;
      if (off) {
        setRemoteApproval({
          off,
          retry: () => void trustRef.current(email, key, level),
        });
      } else {
        setProblem(hostProblem(err));
      }
    } finally {
      if (dialogGen.current === openCycle) setTrustingEmail(null);
    }
  };

  // Retrying from the notice must see the current state, not the render that failed.
  const trustRef = React.useRef(trustAndAllow);
  trustRef.current = trustAndAllow;

  const copyShareLink = async () => {
    if (!myHostDescriptor || !shareOrigin) return;
    const link = buildSharedLink(shareOrigin, sessionId, myHostDescriptor, {
      from: user?.email,
      title,
    });
    setProblem(null);
    try {
      await navigator.clipboard.writeText(link);
      setLinkCopied(true);
      setNote("Share link copied.");
    } catch {
      setProblem("Could not copy the share link.");
    }
  };

  const runPublication = async (
    change: () => Promise<PublicationState>,
    note?: string,
  ) => {
    const openCycle = dialogGen.current;
    setBusy(true);
    setProblem(null);
    try {
      await change();
      queryClient.invalidateQueries({ queryKey: ["session", sessionId] });
      queryClient.invalidateQueries({ queryKey: ["sessions"] });
      if (dialogGen.current !== openCycle) return;
      setStatus(null);
      await readStatus();
      if (dialogGen.current === openCycle) setNote(note ?? null);
    } catch (err) {
      if (dialogGen.current === openCycle) setProblem(hostProblem(err));
    } finally {
      if (dialogGen.current === openCycle) setBusy(false);
    }
  };

  const copyReadOnlyLink = async () => {
    if (!shareOrigin) return;
    const url = new URL(
      `/sessions/${encodeURIComponent(sessionId)}`,
      shareOrigin,
    );
    setProblem(null);
    setNote(null);
    try {
      await navigator.clipboard.writeText(url.href);
      setNote("Read-only link copied.");
    } catch {
      setProblem("Could not copy the read-only link.");
    }
  };

  const state = status?.state ?? null;
  const unpublished = state === "private";
  const showOfflineControls =
    offlineExpanded || (state !== null && state !== "private");

  const typedEmail = searchQuery.trim().toLowerCase();
  const suggestions = (searchResults.data ?? []).filter(
    (u) => !peopleList.includes(u.email.trim().toLowerCase()),
  );
  const canAddTyped =
    EMAIL_RE.test(typedEmail) &&
    !peopleList.includes(typedEmail) &&
    !suggestions.some((u) => u.email.trim().toLowerCase() === typedEmail);
  const showDropdown = searchOpen && (suggestions.length > 0 || canAddTyped);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        aria-describedby="share-desc"
        className="max-h-[90dvh] overflow-y-auto"
        onEscapeKeyDown={(e) => {
          if (showDropdown) {
            e.preventDefault();
            setSearchOpen(false);
          }
        }}
      >
        <DialogHeader>
          <DialogTitle>Share session</DialogTitle>
          <DialogDescription id="share-desc">
            Share “{title}” privately from your host. Nothing is sent to the
            server unless you also turn on the optional offline read-only copy
            below.
          </DialogDescription>
        </DialogHeader>

        {/* Primary section: Private host-to-browser sharing */}
        <section className="space-y-3" aria-label="Private sharing">
          <div className="relative" ref={searchContainerRef}>
            <Input
              type="search"
              role="combobox"
              aria-expanded={showDropdown}
              aria-controls="share-teammate-suggestions"
              aria-autocomplete="list"
              value={searchQuery}
              disabled={access.isError}
              placeholder="Add teammate by email or name…"
              aria-label="Add teammate"
              autoComplete="off"
              onChange={(e) => {
                setSearchQuery(e.target.value);
                setSearchOpen(true);
              }}
              onFocus={() => setSearchOpen(true)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  if (suggestions.length > 0) {
                    addPerson(suggestions[0].email, suggestions[0]);
                  } else if (canAddTyped) {
                    addPerson(typedEmail);
                  }
                } else if (e.key === "Escape" && searchOpen) {
                  e.preventDefault();
                  e.stopPropagation();
                  setSearchOpen(false);
                }
              }}
            />
            {showDropdown && (
              <ul
                id="share-teammate-suggestions"
                role="listbox"
                aria-label="Matching teammates"
                className="absolute z-10 mt-1 max-h-56 w-full overflow-y-auto rounded-lg border border-border bg-card p-1 shadow-xl animate-fade-in"
              >
                {suggestions.map((person) => {
                  const keyCount = newestEs256Keys(person.keys).length;
                  return (
                    <li
                      key={person.email}
                      role="option"
                      aria-selected={false}
                    >
                      <button
                        type="button"
                        onClick={() => addPerson(person.email, person)}
                        className="flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left text-sm transition-colors hover:bg-accent"
                      >
                        <span className="min-w-0">
                          <span className="block truncate">{person.email}</span>
                          {person.display_name && (
                            <span className="block truncate text-xs text-muted-foreground">
                              {person.display_name}
                            </span>
                          )}
                        </span>
                        <span className="shrink-0 text-xs text-muted-foreground">
                          {keyCount === 0
                            ? "No browser key yet"
                            : keyCount === 1
                              ? "Browser ready"
                              : `${keyCount} browsers ready`}
                        </span>
                      </button>
                    </li>
                  );
                })}
                {canAddTyped && (
                  <li role="option" aria-selected={false}>
                    <button
                      type="button"
                      onClick={() => addPerson(typedEmail)}
                      className="flex w-full items-center gap-1 rounded-md px-2.5 py-1.5 text-left text-sm transition-colors hover:bg-accent"
                    >
                      Add <span className="font-medium">{typedEmail}</span>
                    </button>
                  </li>
                )}
              </ul>
            )}
          </div>

          {searchResults.isError && debouncedSearch.trim().length > 0 && (
            <p role="alert" className="text-xs text-destructive">
              Could not search teammates: {hostProblem(searchResults.error)}
            </p>
          )}

          {access.isPending ? (
            <p role="status" className="text-xs text-muted-foreground">
              Loading current host access…
            </p>
          ) : access.isError ? (
            <div
              role="alert"
              className="space-y-1.5 rounded-md border border-border p-2.5 text-xs text-muted-foreground"
            >
              <p>
                Could not load people with private access:{" "}
                {hostProblem(access.error)}
              </p>
              <button
                type="button"
                className="underline hover:text-foreground"
                onClick={() => void access.refetch()}
              >
                Retry
              </button>
            </div>
          ) : peopleList.length > 0 ? (
            <ul className="space-y-2" aria-label="People with private access">
              {peopleList.map((email) => {
                const matched = matchedAgentCreds(email);
                const granted = matched.filter(
                  (c) =>
                    hasSessionCap(c, sessionId, "history.read") ||
                    hasSessionCap(c, sessionId, "session.write"),
                );
                const trustedNotGranted = matched.filter(
                  (c) =>
                    !hasSessionCap(c, sessionId, "history.read") &&
                    !hasSessionCap(c, sessionId, "session.write"),
                );
                const dirEntry = directoryByEmail[email];
                const publishedKeys = newestEs256Keys(dirEntry?.keys ?? []);
                const untrustedPublished = publishedKeys.filter(
                  (k) => !allEnrolledByKid.has(k.kid),
                );
                const enrolledOwnerKeys = publishedKeys.filter(
                  (k) => allEnrolledByKid.get(k.kid)?.kind === "owner",
                );
                const revokedKeys = publishedKeys.filter(
                  (k) => allEnrolledByKid.get(k.kid)?.revoked === true,
                );
                const conflictingAgentCreds = publishedKeys
                  .map((k) => allEnrolledByKid.get(k.kid))
                  .filter(
                    (c): c is AccessCredential =>
                      !!c &&
                      c.kind === "agent" &&
                      !c.revoked &&
                      credentialEmail(c.label) !== email,
                  );
                const level: AccessLevel = draftLevelByEmail[email] ?? "read";
                const showTrustAnother = !!trustAnotherFor[email];

                // State A: Already granted on this session.
                if (granted.length > 0 && !showTrustAnother) {
                  return (
                    <li
                      key={email}
                      data-testid={`person-${email}`}
                      className="space-y-2 rounded-md border border-border p-2.5"
                    >
                      {granted.map((cred) => {
                        const canWrite = hasSessionCap(
                          cred,
                          sessionId,
                          "session.write",
                        );
                        const suffix =
                          granted.length > 1
                            ? ` (${cred.kid.slice(0, 8)})`
                            : "";
                        return (
                          <div
                            key={cred.kid}
                            className="flex flex-wrap items-center justify-between gap-2"
                          >
                            <div className="min-w-0 flex-1">
                              <p className="break-all text-sm font-medium">
                                {email}
                              </p>
                              <p className="text-xs text-muted-foreground">
                                {cred.label.trim().toLowerCase() !== email
                                  ? `${cred.label} · key ${cred.kid.slice(0, 8)}…`
                                  : `Direct from your host · key ${cred.kid.slice(0, 8)}…`}
                              </p>
                            </div>
                            <div className="flex flex-wrap items-center gap-1.5">
                              <div
                                role="group"
                                aria-label={`Access level for ${email}${suffix}`}
                                className="inline-flex rounded-md border border-border p-0.5 text-xs"
                              >
                                <button
                                  type="button"
                                  disabled={anyPrivateBusy}
                                  aria-pressed={!canWrite}
                                  onClick={() =>
                                    void changeSessionLevel(email, cred, "read")
                                  }
                                  className={`rounded px-2 py-1 transition-colors ${
                                    !canWrite
                                      ? "bg-accent font-medium text-foreground"
                                      : "text-muted-foreground hover:text-foreground"
                                  }`}
                                >
                                  Private read
                                </button>
                                <button
                                  type="button"
                                  disabled={anyPrivateBusy}
                                  aria-pressed={canWrite}
                                  onClick={() =>
                                    void changeSessionLevel(
                                      email,
                                      cred,
                                      "write",
                                    )
                                  }
                                  className={`rounded px-2 py-1 transition-colors ${
                                    canWrite
                                      ? "bg-accent font-medium text-foreground"
                                      : "text-muted-foreground hover:text-foreground"
                                  }`}
                                >
                                  Can type
                                </button>
                              </div>
                              <Button
                                size="sm"
                                variant="ghost"
                                disabled={anyPrivateBusy}
                                aria-label={`Remove ${email}${suffix}`}
                                onClick={() =>
                                  void removeSessionAccess(email, cred)
                                }
                              >
                                Remove
                              </Button>
                            </div>
                          </div>
                        );
                      })}
                      {trustedNotGranted.length > 0 && (
                        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-2 text-xs">
                          <span className="text-muted-foreground">
                            Another trusted browser ({trustedNotGranted[0].label}
                            {" · "}
                            {trustedNotGranted[0].kid.slice(0, 8)}…) is not
                            granted here.
                          </span>
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={anyPrivateBusy}
                            onClick={() =>
                              void grantExistingKey(
                                email,
                                trustedNotGranted[0].kid,
                                "read",
                              )
                            }
                          >
                            Allow browser
                          </Button>
                        </div>
                      )}
                      <button
                        type="button"
                        onClick={() => openTrustAnother(email)}
                        className="text-xs text-muted-foreground underline hover:text-foreground"
                      >
                        Trust another browser for {email}
                      </button>
                    </li>
                  );
                }

                const ownerAccess = ownerBrowserAccess(
                  access.data ?? [],
                  email,
                  sessionId,
                );
                if (
                  ownerAccess &&
                  !showTrustAnother &&
                  (ownerAccess !== "trusted" || trustedNotGranted.length === 0)
                ) {
                  return (
                    <li
                      key={email}
                      data-testid={`person-${email}`}
                      className="space-y-2 rounded-md border border-border p-2.5"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <p className="break-all text-sm font-medium">{email}</p>
                        <button
                          type="button"
                          onClick={() => dismissDraft(email)}
                          aria-label={`Dismiss ${email}`}
                          className="text-xs text-muted-foreground hover:text-foreground"
                        >
                          Cancel
                        </button>
                      </div>
                      <p className="text-xs text-muted-foreground">
                        {ownerAccess === "write"
                          ? "Their approved owner browser can already read and type in this session."
                          : ownerAccess === "read"
                            ? "Their approved owner browser can already read this session."
                            : "Their browser is already trusted as an owner device. Manage its permissions in Host access."}
                      </p>
                      <button
                        type="button"
                        onClick={() => openTrustAnother(email)}
                        className="text-xs text-muted-foreground underline hover:text-foreground"
                      >
                        Trust a different browser for {email}
                      </button>
                    </li>
                  );
                }

                // State B: Already trusted on this host from a previous session — 1-click grant.
                if (trustedNotGranted.length > 0 && !showTrustAnother) {
                  const chosenCred =
                    trustedNotGranted.find(
                      (c) => c.kid === selectedKeyByEmail[email],
                    ) ?? trustedNotGranted[0];
                  const rowBusy = updatingKid === chosenCred.kid;
                  return (
                    <li
                      key={email}
                      data-testid={`person-${email}`}
                      className="space-y-2 rounded-md border border-border p-2.5"
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="min-w-0 flex-1">
                          <p className="break-all text-sm font-medium">
                            {email}
                          </p>
                          <p className="text-xs text-muted-foreground">
                            Trusted on your host ({chosenCred.label} · key{" "}
                            {chosenCred.kid.slice(0, 8)}…) · 1 click, no safety
                            code needed
                          </p>
                        </div>
                        <button
                          type="button"
                          onClick={() => dismissDraft(email)}
                          aria-label={`Dismiss ${email}`}
                          className="text-xs text-muted-foreground hover:text-foreground"
                        >
                          Cancel
                        </button>
                      </div>
                      {trustedNotGranted.length > 1 && (
                        <select
                          aria-label={`Choose browser for ${email}`}
                          value={chosenCred.kid}
                          onChange={(e) =>
                            setSelectedKeyByEmail((prev) => ({
                              ...prev,
                              [email]: e.target.value,
                            }))
                          }
                          className="block h-8 w-full rounded-md border border-input bg-card px-2 text-xs"
                        >
                          {trustedNotGranted.map((c) => (
                            <option key={c.kid} value={c.kid}>
                              {c.label} ({c.kid.slice(0, 8)}…)
                            </option>
                          ))}
                        </select>
                      )}
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div
                          role="group"
                          aria-label={`Initial access for ${email}`}
                          className="inline-flex rounded-md border border-border p-0.5 text-xs"
                        >
                          <button
                            type="button"
                            disabled={anyPrivateBusy}
                            aria-pressed={level === "read"}
                            onClick={() =>
                              setDraftLevelByEmail((prev) => ({
                                ...prev,
                                [email]: "read",
                              }))
                            }
                            className={`rounded px-2 py-1 transition-colors ${
                              level === "read"
                                ? "bg-accent font-medium text-foreground"
                                : "text-muted-foreground hover:text-foreground"
                            }`}
                          >
                            Private read
                          </button>
                          <button
                            type="button"
                            disabled={anyPrivateBusy}
                            aria-pressed={level === "write"}
                            onClick={() =>
                              setDraftLevelByEmail((prev) => ({
                                ...prev,
                                [email]: "write",
                              }))
                            }
                            className={`rounded px-2 py-1 transition-colors ${
                              level === "write"
                                ? "bg-accent font-medium text-foreground"
                                : "text-muted-foreground hover:text-foreground"
                            }`}
                          >
                            Can type
                          </button>
                        </div>
                        <Button
                          size="sm"
                          disabled={anyPrivateBusy}
                          onClick={() =>
                            void grantExistingKey(email, chosenCred.kid, level)
                          }
                        >
                          {rowBusy ? "Allowing…" : "Allow"}
                        </Button>
                      </div>
                      <button
                        type="button"
                        onClick={() => openTrustAnother(email)}
                        className="text-xs text-muted-foreground underline hover:text-foreground"
                      >
                        Or trust a different browser for {email}
                      </button>
                    </li>
                  );
                }

                // State C: First-time trust (or trusting another browser) via 6-word safety code.
                const selectedKey =
                  untrustedPublished.find(
                    (k) => k.kid === selectedKeyByEmail[email],
                  ) ?? untrustedPublished[0];
                const isLookingUp = !!loadingEmail[email];
                const lookupError = lookupErrorByEmail[email];
                const code = selectedKey ? codesByKid[selectedKey.kid] : null;
                const confirmed = selectedKey
                  ? !!confirmedByKid[selectedKey.kid]
                  : false;
                const keyUnavailable =
                  hostId === LOCAL_HOST_ID
                    ? localStatus.isError
                    : !myHostKey;

                return (
                  <li
                    key={email}
                    data-testid={`person-${email}`}
                    className="space-y-2.5 rounded-md border border-primary/40 bg-primary/5 p-3"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="break-all text-sm font-medium">
                        {email}
                      </span>
                      <button
                        type="button"
                        onClick={() => dismissDraft(email)}
                        aria-label={`Dismiss ${email}`}
                        className="text-xs text-muted-foreground hover:text-foreground"
                      >
                        Cancel
                      </button>
                    </div>

                    {conflictingAgentCreds.length > 0 &&
                      aliasMismatch?.email !== email && (
                        <AliasMismatchNotice
                          hostId={hostId}
                          email={email}
                          label={conflictingAgentCreds[0].label}
                          kid={conflictingAgentCreds[0].kid}
                          onRetry={() =>
                            void queryClient.invalidateQueries({
                              queryKey: ["host-access", hostId],
                            })
                          }
                        />
                      )}

                    {isLookingUp ? (
                      <p className="text-xs text-muted-foreground">
                        Looking up browser key…
                      </p>
                    ) : lookupError ? (
                      <div className="space-y-2 text-xs text-destructive">
                        <p>Could not look up browser keys: {lookupError}</p>
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() => void lookupPersonKeys(email)}
                        >
                          Retry
                        </Button>
                      </div>
                    ) : selectedKey ? (
                      <>
                        {untrustedPublished.length > 1 && (
                          <select
                            aria-label={`Choose browser for ${email}`}
                            value={selectedKey.kid}
                            onChange={(e) =>
                              setSelectedKeyByEmail((prev) => ({
                                ...prev,
                                [email]: e.target.value,
                              }))
                            }
                            className="block h-8 w-full rounded-md border border-input bg-card px-2 text-xs"
                          >
                            {untrustedPublished.map((k) => (
                              <option key={k.kid} value={k.kid}>
                                {k.label} ({k.kid.slice(0, 8)}…)
                              </option>
                            ))}
                          </select>
                        )}
                        <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                          <span className="text-muted-foreground">
                            Browser: {selectedKey.label}
                          </span>
                          <div
                            role="group"
                            aria-label={`Initial access for ${email}`}
                            className="inline-flex rounded-md border border-border bg-card p-0.5"
                          >
                            <button
                              type="button"
                              disabled={anyPrivateBusy}
                              aria-pressed={level === "read"}
                              onClick={() =>
                                setDraftLevelByEmail((prev) => ({
                                  ...prev,
                                  [email]: "read",
                                }))
                              }
                              className={`rounded px-2 py-1 transition-colors ${
                                level === "read"
                                  ? "bg-accent font-medium text-foreground"
                                  : "text-muted-foreground hover:text-foreground"
                              }`}
                            >
                              Private read
                            </button>
                            <button
                              type="button"
                              disabled={anyPrivateBusy}
                              aria-pressed={level === "write"}
                              onClick={() =>
                                setDraftLevelByEmail((prev) => ({
                                  ...prev,
                                  [email]: "write",
                                }))
                              }
                              className={`rounded px-2 py-1 transition-colors ${
                                level === "write"
                                  ? "bg-accent font-medium text-foreground"
                                  : "text-muted-foreground hover:text-foreground"
                              }`}
                            >
                              Can type
                            </button>
                          </div>
                        </div>

                        {code ? (
                          <div className="space-y-1.5 rounded-md border border-border bg-card p-2.5">
                            <p className="text-xs font-medium text-muted-foreground">
                              First-time safety code
                            </p>
                            <code
                              data-testid={`share-code-${selectedKey.kid}`}
                              className="block rounded bg-muted px-2.5 py-1.5 text-sm font-semibold tracking-wide"
                            >
                              {code}
                            </code>
                            <p className="text-xs text-muted-foreground">
                              Compare these 6 words with {email} once (they see
                              the same code when they open the share link).
                              Future shares with them take 1 click.
                            </p>
                          </div>
                        ) : keyUnavailable ? (
                          <p className="text-xs text-destructive">
                            Safety code unavailable. Reconnect to your host and
                            try again.
                          </p>
                        ) : (
                          <p className="text-xs text-muted-foreground">
                            Loading safety code…
                          </p>
                        )}

                        <label className="flex items-center gap-2 text-xs">
                          <input
                            type="checkbox"
                            checked={confirmed}
                            disabled={!code || anyPrivateBusy}
                            onChange={(e) =>
                              setConfirmedByKid((prev) => ({
                                ...prev,
                                [selectedKey.kid]: e.target.checked,
                              }))
                            }
                            aria-label={`Confirm safety code for ${email}`}
                          />
                          We compared this safety code and it matched.
                        </label>

                        <div className="flex flex-wrap items-center gap-2">
                          <Button
                            size="sm"
                            disabled={!code || !confirmed || anyPrivateBusy}
                            onClick={() =>
                              void trustAndAllow(email, selectedKey, level)
                            }
                          >
                            {trustingEmail === email
                              ? "Trusting…"
                              : "Trust & allow"}
                          </Button>
                          {hostId !== LOCAL_HOST_ID && (
                            <span className="text-xs text-muted-foreground">
                              Your host will ask for your passkey once to trust
                              this browser.
                            </span>
                          )}
                        </div>
                      </>
                    ) : conflictingAgentCreds.length > 0 ? null : revokedKeys.length > 0 ? (
                      <div className="space-y-2 text-xs text-muted-foreground">
                        <p>
                          {email}’s published browser key was previously revoked
                          on this host and cannot be re-enrolled here. Ask them
                          to publish a new browser key, then click Refresh.
                        </p>
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() => void lookupPersonKeys(email)}
                        >
                          Refresh
                        </Button>
                      </div>
                    ) : enrolledOwnerKeys.length > 0 ? (
                      <p className="text-xs text-muted-foreground">
                        {email}’s published browser key is already enrolled as
                        an owner device on this host. Manage owner keys under
                        Settings.
                      </p>
                    ) : (
                      <div className="space-y-2 text-xs text-muted-foreground">
                        <p>
                          {showTrustAnother
                            ? `No additional published browser keys found for ${email}.`
                            : `${email} has not enabled private sharing on their browser yet. Send them the share link below — they’ll be asked once to publish their browser key — then click Refresh.`}
                        </p>
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() => void lookupPersonKeys(email)}
                        >
                          Refresh
                        </Button>
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="text-xs text-muted-foreground">
              No one else has private access to this session yet. Search for a
              teammate above to share directly from your host.
            </p>
          )}

          {myHostDescriptor && shareOrigin ? (
            <div className="space-y-1.5 pt-1">
              <Button
                size="sm"
                variant="outline"
                onClick={() => void copyShareLink()}
              >
                {linkCopied ? "Link copied" : "Copy share link"}
              </Button>
              <p className="text-xs text-muted-foreground">
                Opens privately on your host while online, or falls back to the
                offline copy if enabled.
              </p>
            </div>
          ) : hostId === LOCAL_HOST_ID && myHostDescriptor && !shareOrigin ? (
            <p className="text-xs text-muted-foreground">
              Connect this host to a hosted Conversations server to copy a
              shareable link.
            </p>
          ) : null}
        </section>

        {/* Secondary section: Optional offline server copy (read-only) */}
        <section
          className="space-y-3 rounded-lg border border-border p-3"
          aria-label="Offline server copy"
        >
          <div className="flex items-start justify-between gap-3">
            <label className="flex cursor-pointer items-start gap-2.5">
              <input
                type="checkbox"
                className="mt-0.5"
                checked={showOfflineControls}
                disabled={state !== null && state !== "private"}
                onChange={(e) => setOfflineExpanded(e.target.checked)}
                aria-label="Offline server copy (read-only)"
              />
              <span>
                <span className="block text-sm font-medium">
                  Offline server copy (read-only)
                </span>
                <span className="block text-xs text-muted-foreground">
                  Optional. Uploads a read-only copy to the server so chosen
                  people can read it while your host is offline, and never lets
                  anyone type.
                </span>
              </span>
            </label>
          </div>

          {showOfflineControls && (
            <div className="space-y-3 border-t border-border pt-3">
              {status?.error && (
                <p className="text-sm text-destructive">{status.error}</p>
              )}

              <RadioGroup
                value={visibility}
                onValueChange={(v) => setVisibility(v as Visibility)}
                aria-label="Offline copy visibility"
                disabled={!status}
              >
                <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-border p-2.5">
                  <RadioGroupItem
                    value="organization"
                    id="share-org"
                    aria-label="Entire organization"
                  />
                  <span className="text-sm font-medium">
                    Entire organization
                  </span>
                </label>
                <label className="flex cursor-pointer items-start gap-3 rounded-lg border border-border p-2.5">
                  <RadioGroupItem
                    value="restricted"
                    id="share-restricted"
                    aria-label="Specific people"
                  />
                  <span className="text-sm font-medium">Specific people</span>
                </label>
              </RadioGroup>

              {status && visibility === "restricted" && (
                <EmailAutocomplete
                  selected={offlineEmails}
                  onAdd={(e) => setOfflineEmails((prev) => [...prev, e])}
                  onRemove={(e) =>
                    setOfflineEmails((prev) => prev.filter((x) => x !== e))
                  }
                />
              )}

              <div className="space-y-2">
                {state && state !== "private" && (
                  <p className="text-xs text-muted-foreground">
                    <span data-publication-state>{STATE_LABEL[state]}</span>
                    {status &&
                      ` · ${status.published} published, ${status.pending} waiting`}
                  </p>
                )}
                <div className="flex flex-wrap items-center justify-end gap-2">
                  {(state === "shared" || state === "syncing") &&
                    !local.local &&
                    shareOrigin && (
                      <Button
                        size="sm"
                        variant="outline"
                        className="mr-auto"
                        onClick={() => void copyReadOnlyLink()}
                      >
                        Copy read-only link
                      </Button>
                    )}
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy || !status || unpublished}
                    onClick={() =>
                      void runPublication(() =>
                        hostControl.unsharePublication(hostId, sessionId),
                      )
                    }
                  >
                    Stop sharing
                  </Button>
                  <Button
                    size="sm"
                    disabled={busy || !status}
                    onClick={() =>
                      void runPublication(
                        () =>
                          hostControl.sharePublication(
                            hostId,
                            sessionId,
                            visibility === "organization"
                              ? { visibility: "organization" }
                              : {
                                  visibility: "restricted",
                                  emails: offlineEmails,
                                },
                          ),
                        "Offline read-only copy updated. Server copies never let anyone type.",
                      )
                    }
                  >
                    {busy ? "Sending…" : unpublished ? "Publish" : "Save"}
                  </Button>
                </div>
              </div>
            </div>
          )}
        </section>

        {aliasMismatch && (
          <AliasMismatchNotice
            hostId={hostId}
            email={aliasMismatch.email}
            label={aliasMismatch.label}
            kid={aliasMismatch.kid}
            onRetry={() => {
              setAliasMismatch(null);
              void queryClient.invalidateQueries({
                queryKey: ["host-access", hostId],
              });
            }}
          />
        )}
        {alreadyTrusted && (
          <AlreadyTrustedNotice
            email={alreadyTrusted.email}
            label={alreadyTrusted.label}
            noun="session"
            busy={updatingKid === alreadyTrusted.kid}
            limit={
              alreadyTrusted.limited
                ? alreadyTrustedLimit(alreadyTrusted.email)
                : undefined
            }
            onGive={
              alreadyTrusted.canGive
                ? () => {
                    const pending = alreadyTrusted;
                    void grantExistingKey(
                      pending.email,
                      pending.kid,
                      pending.level,
                    ).then(() => setAlreadyTrusted(null));
                  }
                : undefined
            }
          />
        )}
        {remoteApproval && (
          <RemoteApprovalNotice
            hostId={hostId}
            off={remoteApproval.off}
            onRetry={remoteApproval.retry}
          />
        )}
        {problem && (
          <p role="alert" className="text-sm text-destructive">
            {problem}
          </p>
        )}
        {notice && (
          <p role="status" className="text-sm text-muted-foreground">
            {notice}
          </p>
        )}

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Close
          </Button>
        </DialogFooter>

        <details className="text-sm">
          <summary className="cursor-pointer text-xs text-muted-foreground">
            Advanced: manage session grants and approved keys
          </summary>
          <div className="mt-2">
            <HostSharing session={sessionId} hostId={hostId} />
          </div>
        </details>
      </DialogContent>
    </Dialog>
  );
}
