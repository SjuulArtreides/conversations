import * as React from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { KeyDirectoryUser, PublishedBrowserKey } from "@/lib/api";
import {
  hostControl,
  HostControlError,
  type RemoteApprovalOff,
} from "@/lib/hostControl";
import type { AccessCredential } from "@/lib/privateChannel";
import { useAuth } from "@/lib/useAuth";
import { usePairedHosts } from "@/lib/hostPairing";
import { useDebounce } from "@/lib/useDebounce";
import { shareCode } from "@/lib/pairCode";
import { LOCAL_HOST_ID, localRequest, useLocalHost } from "@/lib/localHost";
import { DESCRIPTOR_PREFIX, parseDescriptor } from "@/lib/hostStatements";
import {
  buildSharedProjectLink,
  buildTrustLabel,
  credentialEmail,
  fetchKeyDirectory,
  hasScopedCap,
  hostedShareOrigin,
  hostShareProblem,
  newestEd25519Keys,
  newestEs256Keys,
  alreadyTrustedLimit,
  alreadyTrustedOf,
  classifyAlreadyTrusted,
  projectGrantScope,
  remoteApprovalOffOf,
  SHARE_EMAIL_RE,
  type ShareAccessLevel,
} from "@/lib/shareHelpers";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { Button } from "./ui/button";
import { RemoteApprovalNotice } from "./RemoteApprovalNotice";
import { AlreadyTrustedNotice } from "./AlreadyTrustedNotice";
import { AliasMismatchNotice } from "./AliasMismatchNotice";
import { Input } from "./ui/input";

interface ProjectShareDialogProps {
  hostId: string;
  projectId: string;
  projectName: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

/**
 * Share dialog for a private project on a paired (or local) host.
 *
 * Uses the exact same host-owned browser-key trust flow as `SessionShareDialog`:
 * first-time sharing compares one 6-word safety code and approves a scoped
 * `Kind::Agent` key on `project:<projectId>` (with `ceiling:session.write`);
 * repeat sharing with an already-trusted teammate is 1 click via
 * `project.grant.add`.
 *
 * Access follows project membership automatically on the host: sessions added
 * to the project become accessible immediately, and removing a session or
 * revoking access cuts it off right away.
 */
export function ProjectShareDialog({
  hostId,
  projectId,
  projectName,
  open,
  onOpenChange,
}: ProjectShareDialogProps) {
  const { user } = useAuth();
  const queryClient = useQueryClient();
  const local = useLocalHost();
  const pairedKey = usePairedHosts().hosts.find((h) => h.id === hostId)?.key;
  const scope = projectGrantScope(projectId);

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
    Record<string, ShareAccessLevel>
  >({});
  const [confirmedByKey, setConfirmedByKey] = React.useState<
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
  const [problem, setProblem] = React.useState<string | null>(null);
  const [alreadyTrusted, setAlreadyTrusted] = React.useState<{
    email: string;
    kid: string;
    label: string;
    level: ShareAccessLevel;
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
  const [notice, setNotice] = React.useState<string | null>(null);

  const dialogGen = React.useRef(0);
  const lookupGenByEmail = React.useRef<Record<string, number>>({});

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
    enabled: open && local.local && hostId === LOCAL_HOST_ID,
    staleTime: 60_000,
    retry: false,
  });

  const hostKey =
    local.local && hostId === LOCAL_HOST_ID
      ? (localStatus.data?.key ?? null)
      : (pairedKey ?? null);

  const hostDescriptor =
    local.local && hostId === LOCAL_HOST_ID
      ? (localStatus.data?.descriptor ?? null)
      : pairedKey
        ? `${DESCRIPTOR_PREFIX}${pairedKey}`
        : null;

  const shareOrigin =
    local.local && hostId === LOCAL_HOST_ID
      ? hostedShareOrigin(localStatus.data?.server)
      : typeof window !== "undefined"
        ? window.location.origin
        : null;

  const shareLink = React.useMemo(() => {
    if (!hostDescriptor || !shareOrigin) return null;
    return buildSharedProjectLink(shareOrigin, projectId, hostDescriptor, {
      from: user?.email ?? null,
      title: projectName,
    });
  }, [hostDescriptor, shareOrigin, projectId, user?.email, projectName]);

  const accessQuery = useQuery({
    queryKey: ["host-access-list", hostId],
    queryFn: () => hostControl.listAccess(hostId),
    enabled: open,
    retry: false,
  });

  const activeAgentCreds = React.useMemo(
    () =>
      (accessQuery.data ?? []).filter(
        (c) => c.kind === "agent" && !c.revoked,
      ),
    [accessQuery.data],
  );

  const existingAgentLabels = React.useMemo(
    () => new Set(activeAgentCreds.map((c) => c.label.trim().toLowerCase())),
    [activeAgentCreds],
  );

  const projectCreds = React.useMemo(
    () =>
      activeAgentCreds.filter(
        (c) =>
          hasScopedCap(c, scope, "history.read") ||
          hasScopedCap(c, scope, "session.write"),
      ),
    [activeAgentCreds, scope],
  );

  const searchResults = useQuery({
    queryKey: ["share-directory-search", hostId, local.local, debouncedSearch],
    queryFn: () =>
      fetchKeyDirectory(hostId, local.local, debouncedSearch.trim()),
    enabled: open && debouncedSearch.trim().length > 0,
    staleTime: 15_000,
    retry: false,
  });

  React.useEffect(() => {
    if (!open) return;
    dialogGen.current += 1;
    lookupGenByEmail.current = {};
    setProblem(null);
    setNotice(null);
    setSearchQuery("");
    setSearchOpen(false);
    setDraftPeople([]);
    setDirectoryByEmail({});
    setLoadingEmail({});
    setLookupErrorByEmail({});
    setSelectedKeyByEmail({});
    setDraftLevelByEmail({});
    setConfirmedByKey({});
    setCodesByKid({});
    setTrustingEmail(null);
    setUpdatingKid(null);
    setTrustAnotherFor({});
    setLinkCopied(false);
    setRemoteApproval(null);
    setAlreadyTrusted(null);
    setAliasMismatch(null);
  }, [open, hostId, projectId]);

  React.useEffect(() => {
    if (!searchOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (
        searchContainerRef.current &&
        !searchContainerRef.current.contains(e.target as Node)
      ) {
        setSearchOpen(false);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [searchOpen]);

  const lookupDirectoryUser = React.useCallback(
    async (rawEmail: string) => {
      const email = rawEmail.trim().toLowerCase();
      if (!email) return;
      const gen = dialogGen.current;
      const reqGen = (lookupGenByEmail.current[email] ?? 0) + 1;
      lookupGenByEmail.current[email] = reqGen;
      setLoadingEmail((prev) => ({ ...prev, [email]: true }));
      setLookupErrorByEmail((prev) => ({ ...prev, [email]: null }));
      try {
        const users = await fetchKeyDirectory(hostId, local.local, email);
        if (
          dialogGen.current !== gen ||
          lookupGenByEmail.current[email] !== reqGen
        ) {
          return;
        }
        const exact =
          users.find((u) => u.email.toLowerCase() === email) ?? null;
        setDirectoryByEmail((prev) => ({ ...prev, [email]: exact }));
        const allKeys = exact
          ? [...newestEs256Keys(exact.keys), ...newestEd25519Keys(exact.keys)]
          : [];
        if (allKeys.length > 0) {
          setSelectedKeyByEmail((prev) =>
            prev[email] && allKeys.some((k) => k.kid === prev[email])
              ? prev
              : { ...prev, [email]: allKeys[0].kid },
          );
        }
      } catch (err) {
        if (
          dialogGen.current !== gen ||
          lookupGenByEmail.current[email] !== reqGen
        ) {
          return;
        }
        setLookupErrorByEmail((prev) => ({
          ...prev,
          [email]: err instanceof Error ? err.message : String(err),
        }));
      } finally {
        if (
          dialogGen.current === gen &&
          lookupGenByEmail.current[email] === reqGen
        ) {
          setLoadingEmail((prev) => ({ ...prev, [email]: false }));
        }
      }
    },
    [hostId, local.local],
  );

  // Compute 6-word safety codes for any selected untrusted browser keys.
  React.useEffect(() => {
    if (!open || !hostKey) return;
    let cancelled = false;
    const keysToCompute: PublishedBrowserKey[] = [];
    for (const email of draftPeople) {
      const entry = directoryByEmail[email];
      if (!entry) continue;
      for (const k of [
        ...newestEs256Keys(entry.keys),
        ...newestEd25519Keys(entry.keys),
      ]) {
        if (!codesByKid[k.kid]) keysToCompute.push(k);
      }
    }
    if (keysToCompute.length === 0) return;
    void (async () => {
      const computed: Record<string, string> = {};
      for (const k of keysToCompute) {
        try {
          computed[k.kid] = await shareCode(hostKey, k.public_key);
        } catch {
          // Ignore malformed directory entries.
        }
      }
      if (!cancelled && Object.keys(computed).length > 0) {
        setCodesByKid((prev) => ({ ...prev, ...computed }));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [open, hostKey, draftPeople, directoryByEmail, codesByKid]);

  const addDraftPerson = (rawEmail: string, preloaded?: KeyDirectoryUser) => {
    const email = rawEmail.trim().toLowerCase();
    if (!email || !SHARE_EMAIL_RE.test(email)) return;
    if (user?.email && email === user.email.toLowerCase()) {
      setProblem("You already own this project on your host.");
      return;
    }
    setProblem(null);
    setNotice(null);
    setSearchQuery("");
    setSearchOpen(false);
    setDraftPeople((prev) => (prev.includes(email) ? prev : [...prev, email]));
    setDraftLevelByEmail((prev) =>
      prev[email] ? prev : { ...prev, [email]: "read" },
    );
    if (preloaded) {
      setDirectoryByEmail((prev) => ({ ...prev, [email]: preloaded }));
      const allKeys = [
        ...newestEs256Keys(preloaded.keys),
        ...newestEd25519Keys(preloaded.keys),
      ];
      if (allKeys.length > 0) {
        setSelectedKeyByEmail((prev) => ({ ...prev, [email]: allKeys[0].kid }));
      }
    } else {
      void lookupDirectoryUser(email);
    }
  };

  const removeDraftPerson = (email: string) => {
    setDraftPeople((prev) => prev.filter((e) => e !== email));
    setTrustAnotherFor((prev) => {
      const next = { ...prev };
      delete next[email];
      return next;
    });
  };

  /** Match trusted agent credentials strictly by email prefix — never by
   * directory `kid` alone — so a compromised key directory cannot alias an
   * already-trusted colleague's key onto another teammate. */
  const matchedAgentCreds = (email: string): AccessCredential[] =>
    activeAgentCreds.filter((c) => credentialEmail(c.label) === email);

  const mismatchedDirCreds = (email: string): AccessCredential[] => {
    const dir = directoryByEmail[email];
    if (!dir) return [];
    const dirKids = new Set(
      [...newestEs256Keys(dir.keys), ...newestEd25519Keys(dir.keys)].map(
        (k) => k.kid,
      ),
    );
    return activeAgentCreds.filter(
      (c) => dirKids.has(c.kid) && credentialEmail(c.label) !== email,
    );
  };

  const refreshAccess = async () => {
    await queryClient.invalidateQueries({
      queryKey: ["host-access-list", hostId],
    });
    await accessQuery.refetch();
  };

  const grantProjectAccess = async (
    kid: string,
    level: ShareAccessLevel,
    email?: string,
  ) => {
    setProblem(null);
    setNotice(null);
    setUpdatingKid(kid);
    try {
      const caps =
        level === "write"
          ? ["history.read", "session.write"]
          : ["history.read"];
      await hostControl.addProjectGrant(projectId, kid, caps, hostId);
      await refreshAccess();
      if (email) removeDraftPerson(email);
      setNotice(
        level === "write"
          ? "Project shared (can type in all sessions in this project)."
          : "Project shared (private read on all sessions in this project).",
      );
    } catch (err) {
      setProblem(hostShareProblem(err));
    } finally {
      setUpdatingKid(null);
    }
  };

  const setProjectCredLevel = async (
    cred: AccessCredential,
    level: ShareAccessLevel,
  ) => {
    setProblem(null);
    setNotice(null);
    setUpdatingKid(cred.kid);
    try {
      const hasRead = hasScopedCap(cred, scope, "history.read");
      const hasWrite = hasScopedCap(cred, scope, "session.write");
      if (level === "write") {
        const toAdd: string[] = [];
        if (!hasRead) toAdd.push("history.read");
        if (!hasWrite) toAdd.push("session.write");
        if (toAdd.length > 0) {
          await hostControl.addProjectGrant(projectId, cred.kid, toAdd, hostId);
        }
      } else {
        if (!hasRead) {
          await hostControl.addProjectGrant(
            projectId,
            cred.kid,
            ["history.read"],
            hostId,
          );
        }
        if (hasWrite) {
          await hostControl.removeProjectGrant(
            projectId,
            cred.kid,
            ["session.write"],
            hostId,
          );
        }
      }
      await refreshAccess();
      setNotice(
        level === "write"
          ? `${cred.label} can now type in sessions in this project.`
          : `${cred.label} now has private read access to this project.`,
      );
    } catch (err) {
      setProblem(hostShareProblem(err));
    } finally {
      setUpdatingKid(null);
    }
  };

  const removeProjectCredAccess = async (cred: AccessCredential) => {
    setProblem(null);
    setNotice(null);
    setUpdatingKid(cred.kid);
    try {
      const caps: string[] = [];
      if (hasScopedCap(cred, scope, "history.read")) caps.push("history.read");
      if (hasScopedCap(cred, scope, "session.write")) {
        caps.push("session.write");
      }
      if (caps.length > 0) {
        await hostControl.removeProjectGrant(projectId, cred.kid, caps, hostId);
      }
      await refreshAccess();
      setNotice(`Removed project access for ${cred.label}.`);
    } catch (err) {
      setProblem(hostShareProblem(err));
    } finally {
      setUpdatingKid(null);
    }
  };

  const trustAndAllow = async (
    email: string,
    key: PublishedBrowserKey,
    level: ShareAccessLevel,
  ) => {
    setProblem(null);
    setNotice(null);
    setRemoteApproval(null);
    setAlreadyTrusted(null);
    setAliasMismatch(null);
    setTrustingEmail(email);
    // A refusal or success that lands after the dialog moved to another
    // project or host must not touch the new one.
    const gen = dialogGen.current;
    try {
      const isMachineAgent = key.alg === "ed25519";
      const label = buildTrustLabel(email, key.label, existingAgentLabels);
      const grants = isMachineAgent
        ? [`history.read:${scope}`]
        : level === "write"
          ? [`history.read:${scope}`, `session.write:${scope}`]
          : [`history.read:${scope}`, "ceiling:session.write"];
      await hostControl.trustPublishedBrowser(hostId, {
        kid: key.kid,
        public_key: key.public_key,
        label,
        grants,
        kind: "agent",
        ...(isMachineAgent ? { alg: "ed25519" as const } : {}),
        compared: true,
      });
      await refreshAccess();
      if (dialogGen.current !== gen) return;
      removeDraftPerson(email);
      setNotice(
        isMachineAgent
          ? `Trusted ${email}’s coding agent key (MCP read-only) for this project.`
          : `Trusted ${email} and shared this project (${level === "write" ? "can type" : "private read"}).`,
      );
    } catch (err) {
      if (dialogGen.current !== gen) return;
      const existing = alreadyTrustedOf(err);
      const off = remoteApprovalOffOf(err);
      if (existing) {
        const effective: ShareAccessLevel =
          key.alg === "ed25519" ? "read" : level;
        // Show the person under "People with project access" if they are there.
        await refreshAccess().catch(() => undefined);
        if (dialogGen.current !== gen) return;
        const outcome = classifyAlreadyTrusted(email, existing);
        if (outcome === "has_access") {
          removeDraftPerson(email);
          setNotice(
            `${email} already has access to this project (${effective === "write" ? "can type" : "private read"}).`,
          );
        } else if (outcome === "mismatch") {
          setAliasMismatch({ email, kid: key.kid, label: existing.label });
        } else {
          setAlreadyTrusted({
            email,
            kid: key.kid,
            label: existing.label,
            level: effective,
            canGive: outcome === "offer",
            limited: outcome === "limited",
          });
        }
      } else if (off) {
        setRemoteApproval({
          off,
          retry: () => void trustAndAllow(email, key, level),
        });
      } else {
        setProblem(hostShareProblem(err));
      }
    } finally {
      if (dialogGen.current === gen) setTrustingEmail(null);
    }
  };

  const copyShareLink = async () => {
    if (!shareLink) return;
    try {
      await navigator.clipboard.writeText(shareLink);
      setLinkCopied(true);
      setTimeout(() => setLinkCopied(false), 2000);
    } catch {
      setProblem("Could not copy share link to clipboard.");
    }
  };

  const suggestions = React.useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const seen = new Set<string>();
    const out: Array<{
      email: string;
      displayName: string | null;
      trusted: boolean;
      hasKeys: boolean;
      dirUser?: KeyDirectoryUser;
    }> = [];
    const ownEmail = user?.email?.toLowerCase();
    for (const c of activeAgentCreds) {
      const email = credentialEmail(c.label);
      if (!SHARE_EMAIL_RE.test(email) || email === ownEmail || seen.has(email)) {
        continue;
      }
      if (!q || email.includes(q)) {
        seen.add(email);
        out.push({ email, displayName: null, trusted: true, hasKeys: true });
      }
    }
    for (const u of searchResults.data ?? []) {
      const email = u.email.toLowerCase();
      if (email === ownEmail) continue;
      const existing = out.find((item) => item.email === email);
      const hasAnyKey =
        newestEs256Keys(u.keys).length > 0 ||
        newestEd25519Keys(u.keys).length > 0;
      if (existing) {
        existing.displayName = u.display_name ?? existing.displayName;
        existing.dirUser = u;
        existing.hasKeys = hasAnyKey;
      } else {
        seen.add(email);
        out.push({
          email,
          displayName: u.display_name ?? null,
          trusted: false,
          hasKeys: hasAnyKey,
          dirUser: u,
        });
      }
    }
    return out;
  }, [searchQuery, activeAgentCreds, searchResults.data, user?.email]);

  const accessOffline =
    accessQuery.error instanceof HostControlError &&
    accessQuery.error.code === "offline";

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] max-w-lg overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Share project</DialogTitle>
          <DialogDescription>
            Share <span className="text-foreground">{projectName}</span>{" "}
            directly from your host. Nothing is sent to the server, and access
            follows every session you add or remove from this project.
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4">
          <div className="space-y-2">
            <label
              htmlFor="share-project-teammate-search"
              className="text-xs font-medium text-muted-foreground"
            >
              Add teammate
            </label>
            <div ref={searchContainerRef} className="relative">
              <div className="flex gap-2">
                <Input
                  id="share-project-teammate-search"
                  type="text"
                  value={searchQuery}
                  onFocus={() => setSearchOpen(true)}
                  onChange={(e) => {
                    setSearchQuery(e.target.value);
                    setSearchOpen(true);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      const trimmed = searchQuery.trim().toLowerCase();
                      if (SHARE_EMAIL_RE.test(trimmed)) {
                        const match = suggestions.find(
                          (s) => s.email === trimmed,
                        );
                        addDraftPerson(trimmed, match?.dirUser);
                      } else if (suggestions.length === 1) {
                        addDraftPerson(
                          suggestions[0].email,
                          suggestions[0].dirUser,
                        );
                      }
                    } else if (e.key === "Escape") {
                      setSearchOpen(false);
                    }
                  }}
                  placeholder="Search by email or name…"
                  autoComplete="off"
                />
                {SHARE_EMAIL_RE.test(searchQuery.trim()) && (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      const trimmed = searchQuery.trim().toLowerCase();
                      const match = suggestions.find(
                        (s) => s.email === trimmed,
                      );
                      addDraftPerson(trimmed, match?.dirUser);
                    }}
                  >
                    Add
                  </Button>
                )}
              </div>

              {searchOpen &&
                (suggestions.length > 0 || searchResults.isFetching) && (
                  <ul
                    role="listbox"
                    aria-label="Teammates"
                    className="absolute z-20 mt-1 max-h-52 w-full overflow-auto rounded-md border border-border bg-popover p-1 text-sm shadow-md"
                  >
                    {suggestions.map((s) => (
                      <li key={s.email} role="option" aria-selected={false}>
                        <button
                          type="button"
                          className="flex w-full items-center justify-between gap-2 rounded-sm px-2.5 py-1.5 text-left hover:bg-accent"
                          onMouseDown={(e) => {
                            e.preventDefault();
                            addDraftPerson(s.email, s.dirUser);
                          }}
                        >
                          <span className="min-w-0 truncate">
                            <span className="font-medium text-foreground">
                              {s.email}
                            </span>
                            {s.displayName && (
                              <span className="ml-1.5 text-xs text-muted-foreground">
                                {s.displayName}
                              </span>
                            )}
                          </span>
                          <span className="shrink-0 text-[11px] text-muted-foreground">
                            {s.trusted
                              ? "Trusted"
                              : s.hasKeys
                                ? "Ready"
                                : "No key yet"}
                          </span>
                        </button>
                      </li>
                    ))}
                    {searchResults.isFetching && suggestions.length === 0 && (
                      <li className="px-2.5 py-1.5 text-xs text-muted-foreground">
                        Searching…
                      </li>
                    )}
                  </ul>
                )}
            </div>
          </div>

          {draftPeople.length > 0 && (
            <div className="space-y-3" data-testid="project-share-draft-list">
              {draftPeople.map((email) => {
                const trusted = matchedAgentCreds(email);
                const dir = directoryByEmail[email];
                const isLookingUp = !!loadingEmail[email];
                const lookupErr = lookupErrorByEmail[email];
                const dirKeys = dir
                  ? [
                      ...newestEs256Keys(dir.keys),
                      ...newestEd25519Keys(dir.keys),
                    ]
                  : [];
                const trustedKids = new Set(trusted.map((c) => c.kid));
                const untrustedKeys = dirKeys.filter(
                  (k) => !trustedKids.has(k.kid),
                );
                const level = draftLevelByEmail[email] ?? "read";
                const wantTrustAnother = !!trustAnotherFor[email];
                const mismatched = mismatchedDirCreds(email);
                const knownLabel =
                  mismatched[0]?.label ??
                  (aliasMismatch?.email === email
                    ? aliasMismatch.label
                    : alreadyTrusted?.email === email
                      ? alreadyTrusted.label
                      : null);

                if (trusted.length > 0 && !wantTrustAnother) {
                  return (
                    <div
                      key={email}
                      className="space-y-2 rounded-lg border border-border bg-card/60 p-3"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="min-w-0">
                          <div className="truncate text-sm font-medium text-foreground">
                            {email}
                          </div>
                          <div className="text-xs text-muted-foreground">
                            Already trusted on this host
                          </div>
                        </div>
                        <button
                          type="button"
                          className="text-xs text-muted-foreground hover:text-foreground"
                          onClick={() => removeDraftPerson(email)}
                        >
                          Cancel
                        </button>
                      </div>

                      {trusted.map((cred) => {
                        const isMachineAgent = cred.alg === "ed25519";
                        const alreadyOnProject =
                          hasScopedCap(cred, scope, "history.read") ||
                          hasScopedCap(cred, scope, "session.write");
                        return (
                          <div
                            key={cred.kid}
                            className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border/70 bg-background/60 px-2.5 py-2"
                          >
                            <span className="truncate text-xs text-foreground">
                              {cred.label}
                              {isMachineAgent && (
                                <span className="ml-1.5 rounded bg-muted px-1.5 py-0.5 text-[10px] font-medium text-muted-foreground">
                                  MCP agent · Read-only
                                </span>
                              )}
                            </span>
                            {alreadyOnProject ? (
                              <span className="text-xs text-muted-foreground">
                                Already has access below
                              </span>
                            ) : (
                              <div className="flex items-center gap-1.5">
                                {!isMachineAgent && (
                                  <div className="inline-flex rounded-md border border-border p-0.5 text-xs">
                                    <button
                                      type="button"
                                      className={`rounded px-2 py-0.5 ${
                                        level === "read"
                                          ? "bg-accent font-medium text-foreground"
                                          : "text-muted-foreground"
                                      }`}
                                      onClick={() =>
                                        setDraftLevelByEmail((prev) => ({
                                          ...prev,
                                          [email]: "read",
                                        }))
                                      }
                                    >
                                      Private read
                                    </button>
                                    <button
                                      type="button"
                                      className={`rounded px-2 py-0.5 ${
                                        level === "write"
                                          ? "bg-accent font-medium text-foreground"
                                          : "text-muted-foreground"
                                      }`}
                                      onClick={() =>
                                        setDraftLevelByEmail((prev) => ({
                                          ...prev,
                                          [email]: "write",
                                        }))
                                      }
                                    >
                                      Can type
                                    </button>
                                  </div>
                                )}
                                <Button
                                  type="button"
                                  size="sm"
                                  disabled={updatingKid === cred.kid}
                                  onClick={() =>
                                    void grantProjectAccess(
                                      cred.kid,
                                      isMachineAgent ? "read" : level,
                                      email,
                                    )
                                  }
                                >
                                  {updatingKid === cred.kid
                                    ? "Sharing…"
                                    : "Allow"}
                                </Button>
                              </div>
                            )}
                          </div>
                        );
                      })}

                      <button
                        type="button"
                        className="text-xs text-muted-foreground underline-offset-2 hover:text-foreground hover:underline"
                        onClick={() => {
                          setTrustAnotherFor((prev) => ({
                            ...prev,
                            [email]: true,
                          }));
                          void lookupDirectoryUser(email);
                        }}
                      >
                        Trust another browser or coding agent for {email}
                      </button>
                    </div>
                  );
                }

                const candidateKeys =
                  trusted.length > 0 ? untrustedKeys : dirKeys;
                const chosenKid =
                  selectedKeyByEmail[email] &&
                  candidateKeys.some((k) => k.kid === selectedKeyByEmail[email])
                    ? selectedKeyByEmail[email]
                    : (candidateKeys[0]?.kid ?? "");
                const chosenKey =
                  candidateKeys.find((k) => k.kid === chosenKid) ?? null;
                const code = chosenKey ? codesByKid[chosenKey.kid] : null;
                const confirmKey = chosenKey
                  ? `${hostId}:${email}:${chosenKey.kid}`
                  : "";
                const confirmed = confirmKey ? !!confirmedByKey[confirmKey] : false;

                return (
                  <div
                    key={email}
                    className="space-y-2.5 rounded-lg border border-border bg-card/60 p-3"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="min-w-0">
                        <div className="truncate text-sm font-medium text-foreground">
                          {email}
                        </div>
                        <div className="text-xs text-muted-foreground">
                          {knownLabel
                            ? `Already trusted on your host as '${knownLabel}'`
                            : "First time sharing with this browser"}
                        </div>
                      </div>
                      <button
                        type="button"
                        className="text-xs text-muted-foreground hover:text-foreground"
                        onClick={() => removeDraftPerson(email)}
                      >
                        Cancel
                      </button>
                    </div>

                    {isLookingUp ? (
                      <p className="text-xs text-muted-foreground">
                        Looking up browser keys…
                      </p>
                    ) : lookupErr ? (
                      <div className="flex items-center justify-between gap-2 text-xs text-destructive">
                        <span>Could not look up keys: {lookupErr}</span>
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          onClick={() => void lookupDirectoryUser(email)}
                        >
                          Retry
                        </Button>
                      </div>
                    ) : !chosenKey ? (
                      <div className="space-y-2 rounded-md border border-border/70 bg-background/60 p-2.5 text-xs text-muted-foreground">
                        <p>
                          <span className="font-medium text-foreground">
                            {email}
                          </span>{" "}
                          {trusted.length > 0
                            ? "has no other published browser keys yet."
                            : "hasn’t enabled private sharing on their browser yet."}
                        </p>
                        <p>
                          Send them the share link below — they’ll see a
                          one-click prompt to publish their browser key, then
                          click Refresh here.
                        </p>
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          onClick={() => void lookupDirectoryUser(email)}
                        >
                          Refresh
                        </Button>
                      </div>
                    ) : (
                      <div className="space-y-2.5">
                        {mismatched.length > 0 &&
                          aliasMismatch?.email !== email && (
                            <AliasMismatchNotice
                              hostId={hostId}
                              email={email}
                              label={mismatched[0].label}
                              kid={mismatched[0].kid}
                              onRetry={() => {
                                void refreshAccess();
                                void lookupDirectoryUser(email);
                              }}
                            />
                          )}
                        {candidateKeys.length > 1 && (
                          <div className="space-y-1">
                            <label
                              htmlFor={`project-browser-key-${email}`}
                              className="text-xs text-muted-foreground"
                            >
                              Device or coding agent
                            </label>
                            <select
                              id={`project-browser-key-${email}`}
                              className="w-full rounded-md border border-input bg-background px-2.5 py-1.5 text-xs text-foreground"
                              value={chosenKey.kid}
                              onChange={(e) =>
                                setSelectedKeyByEmail((prev) => ({
                                  ...prev,
                                  [email]: e.target.value,
                                }))
                              }
                            >
                              {candidateKeys.map((k) => (
                                <option key={k.kid} value={k.kid}>
                                  {k.alg === "ed25519"
                                    ? `${k.label} (Coding agent · MCP read-only)`
                                    : `${k.label} (Browser)`}
                                </option>
                              ))}
                            </select>
                          </div>
                        )}

                        <div className="rounded-md border border-border/70 bg-background/70 p-2.5">
                          <div className="text-[11px] uppercase tracking-wider text-muted-foreground">
                            Safety code ({chosenKey.label})
                          </div>
                          <div
                            className="mt-1 font-mono text-sm font-semibold tracking-wide text-foreground"
                            data-testid={`project-share-code-${email}`}
                          >
                            {code ?? "Computing code…"}
                          </div>
                          <p className="mt-1 text-xs text-muted-foreground">
                            {chosenKey.alg === "ed25519"
                              ? `Ask ${email} to confirm these 6 words match on their project page (Connected machines → Agent search). Coding agents only get read-only MCP search for sessions in this project.`
                              : `Ask ${email} to confirm these 6 words match on their screen. You only do this once for this browser.`}
                          </p>
                        </div>

                        {chosenKey.alg === "ed25519" ? (
                          <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
                            <span>Project access</span>
                            <span className="rounded bg-muted px-2 py-0.5 font-medium text-foreground">
                              MCP read-only
                            </span>
                          </div>
                        ) : (
                          <>
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <span className="text-xs text-muted-foreground">
                                Project access
                              </span>
                              <div className="inline-flex rounded-md border border-border p-0.5 text-xs">
                                <button
                                  type="button"
                                  className={`rounded px-2 py-0.5 ${
                                    level === "read"
                                      ? "bg-accent font-medium text-foreground"
                                      : "text-muted-foreground"
                                  }`}
                                  onClick={() =>
                                    setDraftLevelByEmail((prev) => ({
                                      ...prev,
                                      [email]: "read",
                                    }))
                                  }
                                >
                                  Private read
                                </button>
                                <button
                                  type="button"
                                  className={`rounded px-2 py-0.5 ${
                                    level === "write"
                                      ? "bg-accent font-medium text-foreground"
                                      : "text-muted-foreground"
                                  }`}
                                  onClick={() =>
                                    setDraftLevelByEmail((prev) => ({
                                      ...prev,
                                      [email]: "write",
                                    }))
                                  }
                                >
                                  Can type
                                </button>
                              </div>
                            </div>
                            {level === "write" && (
                              <p className="text-xs text-muted-foreground">
                                Can type lets {email} type into any current or
                                future session in this project (including
                                triggering agent commands).
                              </p>
                            )}
                          </>
                        )}

                        <label className="flex cursor-pointer items-start gap-2 text-xs text-foreground">
                          <input
                            type="checkbox"
                            className="mt-0.5"
                            aria-label={`Confirm safety code for ${email}`}
                            checked={confirmed}
                            onChange={(e) =>
                              setConfirmedByKey((prev) => ({
                                ...prev,
                                [confirmKey]: e.target.checked,
                              }))
                            }
                          />
                          <span>
                            I confirmed the 6-word safety code matches {email}’s
                            screen.
                          </span>
                        </label>

                        <Button
                          type="button"
                          size="sm"
                          disabled={
                            !confirmed || !code || trustingEmail === email
                          }
                          onClick={() =>
                            void trustAndAllow(email, chosenKey, level)
                          }
                        >
                          {trustingEmail === email
                            ? "Trusting…"
                            : "Trust & allow"}
                        </Button>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}

          <div className="space-y-2">
            <div className="text-xs font-medium text-muted-foreground">
              People with project access
            </div>
            {accessQuery.isLoading ? (
              <p className="text-xs text-muted-foreground">
                Checking host access…
              </p>
            ) : accessOffline ? (
              <p role="alert" className="text-xs text-muted-foreground">
                Your host is offline. Reconnect your host to view or change
                private project sharing.
              </p>
            ) : accessQuery.isError ? (
              <div
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-destructive/40 bg-destructive/10 px-2.5 py-2 text-xs text-destructive"
              >
                <span>
                  Could not check who currently has access:{" "}
                  {hostShareProblem(accessQuery.error)}
                </span>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => void accessQuery.refetch()}
                >
                  Retry
                </Button>
              </div>
            ) : projectCreds.length === 0 ? (
              <p className="text-xs text-muted-foreground">
                Only you can view this project right now.
              </p>
            ) : (
              <ul className="space-y-1.5" data-testid="project-access-list">
                {projectCreds.map((cred) => {
                  const isMachineAgent = cred.alg === "ed25519";
                  const canWrite =
                    !isMachineAgent &&
                    hasScopedCap(cred, scope, "session.write");
                  const busyCred = updatingKid === cred.kid;
                  return (
                    <li
                      key={cred.kid}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-card/40 px-3 py-2"
                    >
                      <span className="min-w-0 truncate text-sm text-foreground">
                        {cred.label}
                      </span>
                      <div className="flex items-center gap-1.5">
                        {isMachineAgent ? (
                          <span className="rounded-md border border-border bg-muted/60 px-2 py-1 text-xs font-medium text-muted-foreground">
                            MCP agent · Read-only
                          </span>
                        ) : (
                          <div className="inline-flex rounded-md border border-border p-0.5 text-xs">
                            <button
                              type="button"
                              disabled={busyCred}
                              aria-pressed={!canWrite}
                              className={`rounded px-2 py-0.5 ${
                                !canWrite
                                  ? "bg-accent font-medium text-foreground"
                                  : "text-muted-foreground"
                              }`}
                              onClick={() =>
                                canWrite &&
                                void setProjectCredLevel(cred, "read")
                              }
                            >
                              Private read
                            </button>
                            <button
                              type="button"
                              disabled={busyCred}
                              aria-pressed={canWrite}
                              className={`rounded px-2 py-0.5 ${
                                canWrite
                                  ? "bg-accent font-medium text-foreground"
                                  : "text-muted-foreground"
                              }`}
                              onClick={() =>
                                !canWrite &&
                                void setProjectCredLevel(cred, "write")
                              }
                            >
                              Can type
                            </button>
                          </div>
                        )}
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={busyCred}
                          onClick={() => void removeProjectCredAccess(cred)}
                        >
                          Remove
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>

          {shareLink ? (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-card/40 px-3 py-2">
              <div className="min-w-0">
                <div className="text-xs font-medium text-foreground">
                  Share link
                </div>
                <div className="text-xs text-muted-foreground">
                  Send this to teammates so they can open this project directly
                  from your host.
                </div>
              </div>
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={() => void copyShareLink()}
              >
                {linkCopied ? "Link copied" : "Copy share link"}
              </Button>
            </div>
          ) : local.local && hostId === LOCAL_HOST_ID ? (
            <p className="text-xs text-muted-foreground">
              Share links require a hosted Conversations server URL configured
              on this host.
            </p>
          ) : null}

          {notice && <p className="text-xs text-muted-foreground">{notice}</p>}
          {aliasMismatch && (
            <AliasMismatchNotice
              hostId={hostId}
              email={aliasMismatch.email}
              label={aliasMismatch.label}
              kid={aliasMismatch.kid}
              onRetry={() => {
                setAliasMismatch(null);
                void refreshAccess();
              }}
            />
          )}
          {alreadyTrusted && (
            <AlreadyTrustedNotice
              email={alreadyTrusted.email}
              label={alreadyTrusted.label}
              noun="project"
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
                      void grantProjectAccess(
                        pending.kid,
                        pending.level,
                        pending.email,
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
            <p role="alert" className="text-xs text-destructive">
              {problem}
            </p>
          )}
        </div>

        <DialogFooter>
          <Button
            type="button"
            variant="ghost"
            onClick={() => onOpenChange(false)}
          >
            Close
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
