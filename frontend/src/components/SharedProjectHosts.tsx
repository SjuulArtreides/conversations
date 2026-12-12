import * as React from "react";
import { useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api";
import { hostControl, HostControlError, unlockAgain } from "@/lib/hostControl";
import { isPinned, usePairedHosts } from "@/lib/hostPairing";
import { saveSharedHost, useSharedHosts } from "@/lib/sharedHosts";
import { DESCRIPTOR_PREFIX, parseDescriptor } from "@/lib/hostStatements";
import { privateProjects } from "@/lib/privateProjects";
import { listSessions, type SessionEntry } from "@/lib/privateChannel";
import { toBase64 } from "@/lib/hostAuth";
import { shareCode } from "@/lib/pairCode";
import { useBrowserPublication } from "@/lib/browserPublication";
import { useLocalHost } from "@/lib/localHost";
import { defaultSettingsQuery, waitForLive } from "./HostActions";
import { BrowserKeyPrompt } from "./BrowserKeyPrompt";
import { ProjectShareDialog } from "./ProjectShareDialog";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import { useToast } from "./ui/toast";
import type { Project, ProjectHost } from "@/lib/types";

export interface LinkedHostSession {
  hostId: string;
  hostLabel: string;
  ownerEmail: string | null;
  ownHost: boolean;
  session: SessionEntry;
}

interface SharedProjectHostsProps {
  project: Project;
  hosts: ProjectHost[];
  isOwner: boolean;
  onSessionsChange: (sessions: LinkedHostSession[]) => void;
  onOpenSession: (sessionId: string, hostId: string) => void;
}

/**
 * Manages linked machines (both your own paired hosts like MacBook + Coder,
 * and teammates' contributor hosts) on a shared server project, and fetches
 * their live private sessions directly host-to-browser with zero server
 * authority.
 */
export function SharedProjectHosts({
  project,
  hosts,
  isOwner,
  onSessionsChange,
  onOpenSession,
}: SharedProjectHostsProps) {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const local = useLocalHost();
  const { hosts: pairedHosts } = usePairedHosts();
  const sharedHosts = useSharedHosts();

  const pinnedHosts = React.useMemo(
    () => (local.local ? [] : pairedHosts.filter(isPinned)),
    [local.local, pairedHosts],
  );
  const pinnedById = React.useMemo(
    () => new Map(pinnedHosts.map((h) => [h.id, h])),
    [pinnedHosts],
  );
  const sharedById = React.useMemo(
    () => new Map(sharedHosts.map((h) => [h.id, h])),
    [sharedHosts],
  );

  const linkedIds = React.useMemo(
    () => new Set(hosts.map((h) => h.host_id)),
    [hosts],
  );
  const unlinkedOwnHosts = React.useMemo(
    () => pinnedHosts.filter((h) => !linkedIds.has(h.id)),
    [pinnedHosts, linkedIds],
  );
  const linkedOwnHosts = React.useMemo(
    () => hosts.filter((h) => pinnedById.has(h.host_id)),
    [hosts, pinnedById],
  );
  const colleagueHosts = React.useMemo(
    () => hosts.filter((h) => !pinnedById.has(h.host_id)),
    [hosts, pinnedById],
  );

  const [linkingHostId, setLinkingHostId] = React.useState<string | null>(null);
  const [unlinkingHostId, setUnlinkingHostId] = React.useState<string | null>(
    null,
  );
  const [connectingHostId, setConnectingHostId] = React.useState<string | null>(
    null,
  );
  const [startingHostId, setStartingHostId] = React.useState<string | null>(
    null,
  );
  const [unlockingHostId, setUnlockingHostId] = React.useState<string | null>(
    null,
  );
  const [togglingPeerHostId, setTogglingPeerHostId] = React.useState<
    string | null
  >(null);
  const [manageHostId, setManageHostId] = React.useState<string | null>(null);
  const [pendingAdopt, setPendingAdopt] = React.useState<{
    host: { id: string; key: string; label: string };
    localName: string;
  } | null>(null);

  // Query each linked own host's real local project name so Manage host access
  // always displays the host's own title rather than an untrusted server title.
  const ownProjectQueries = useQueries({
    queries: linkedOwnHosts.map((h) => ({
      queryKey: ["private", h.host_id, "projects"] as const,
      queryFn: () => privateProjects.list(h.host_id),
      retry: false,
      staleTime: 30_000,
    })),
  });

  // Query pinned colleague MCP search peers on each linked own host.
  const ownPeerQueries = useQueries({
    queries: linkedOwnHosts.map((h) => ({
      queryKey: ["private", h.host_id, "project-peers", project.id] as const,
      queryFn: () => privateProjects.listPeers(h.host_id, project.id),
      retry: false,
      staleTime: 15_000,
    })),
  });

  const pinnedPeerIdsByOwnHost = React.useMemo(() => {
    const map = new Map<string, Set<string>>();
    linkedOwnHosts.forEach((h, idx) => {
      const peers = ownPeerQueries[idx]?.data?.peers ?? [];
      map.set(h.host_id, new Set(peers.map((p) => p.host_id)));
    });
    return map;
  }, [linkedOwnHosts, ownPeerQueries]);

  const ownAgentKeys = React.useMemo(() => {
    const out: Array<{ hostId: string; label: string; publicKey: string }> = [];
    linkedOwnHosts.forEach((h, idx) => {
      const pub = ownPeerQueries[idx]?.data?.agent_public_key;
      if (pub) {
        const label = pinnedById.get(h.host_id)?.label ?? h.label;
        out.push({ hostId: h.host_id, label, publicKey: pub });
      }
    });
    return out;
  }, [linkedOwnHosts, ownPeerQueries, pinnedById]);

  const localProjectNameByHostId = React.useMemo(() => {
    const map = new Map<string, string>();
    linkedOwnHosts.forEach((h, idx) => {
      const found = ownProjectQueries[idx]?.data?.find(
        (p) => p.id === project.id,
      );
      if (found?.name) map.set(h.host_id, found.name);
    });
    return map;
  }, [linkedOwnHosts, ownProjectQueries, project.id]);

  // Query live/recent private sessions from each linked own host.
  const ownSessionQueries = useQueries({
    queries: linkedOwnHosts.map((h) => ({
      queryKey: ["shared-project", project.id, "own-host", h.host_id] as const,
      queryFn: () =>
        hostControl.privateRead(
          h.host_id,
          (channel) => listSessions(channel),
          { allowUnlock: false },
        ),
      retry: false,
      staleTime: 10_000,
      refetchInterval: 10_000,
    })),
  });

  // For each connected colleague host (saved in sharedHosts), probe project
  // access via `projects.shared.list` and read member sessions directly.
  const connectedColleagueHosts = React.useMemo(
    () => colleagueHosts.filter((h) => sharedById.has(h.host_id)),
    [colleagueHosts, sharedById],
  );

  const colleagueProjectQueries = useQueries({
    queries: connectedColleagueHosts.map((h) => ({
      queryKey: [
        "shared-project",
        project.id,
        "colleague-probe",
        h.host_id,
      ] as const,
      queryFn: () => privateProjects.listShared(h.host_id),
      retry: false,
      refetchInterval: 10_000,
    })),
  });

  const colleagueSessionQueries = useQueries({
    queries: connectedColleagueHosts.map((h, idx) => {
      const granted =
        colleagueProjectQueries[idx]?.data?.some((p) => p.id === project.id) ??
        false;
      return {
        queryKey: [
          "shared-project",
          project.id,
          "colleague-sessions",
          h.host_id,
        ] as const,
        queryFn: () =>
          hostControl.privateRead(
            h.host_id,
            (channel) => listSessions(channel),
            { allowUnlock: false },
          ),
        enabled: granted,
        retry: false,
        refetchInterval: 10_000,
      };
    }),
  });

  const needsBrowserKey = connectedColleagueHosts.some(
    (_, idx) =>
      colleagueProjectQueries[idx]?.isFetched &&
      !(
        colleagueProjectQueries[idx]?.data?.some((p) => p.id === project.id) ??
        false
      ),
  );
  const { key: browserKeyQuery, registration } = useBrowserPublication(
    !local.local && connectedColleagueHosts.length > 0,
  );

  const lastSessionsKeyRef = React.useRef<string | null>(null);

  // Evict cached colleague sessions as soon as the host stops listing this project.
  React.useEffect(() => {
    connectedColleagueHosts.forEach((h, idx) => {
      const probe = colleagueProjectQueries[idx];
      const granted =
        probe?.data?.some((p) => p.id === project.id) ?? false;
      if (probe?.isFetched && !granted) {
        queryClient.removeQueries({
          queryKey: [
            "shared-project",
            project.id,
            "colleague-sessions",
            h.host_id,
          ],
          exact: true,
        });
      }
    });
  }, [
    project.id,
    connectedColleagueHosts,
    colleagueProjectQueries,
    queryClient,
  ]);

  // Merge sessions from all linked own hosts + currently-granted colleague hosts.
  // Only notify parent when the merged session list actually changes so
  // fresh `useQueries` array references never cause a render loop.
  React.useEffect(() => {
    const merged: LinkedHostSession[] = [];
    linkedOwnHosts.forEach((h, idx) => {
      const list = ownSessionQueries[idx]?.data ?? [];
      const hostLabel = pinnedById.get(h.host_id)?.label ?? h.label;
      for (const session of list) {
        if (session.project_id === project.id) {
          merged.push({
            hostId: h.host_id,
            hostLabel,
            ownerEmail: h.owner_email,
            ownHost: true,
            session,
          });
        }
      }
    });
    connectedColleagueHosts.forEach((h, idx) => {
      const granted =
        colleagueProjectQueries[idx]?.data?.some((p) => p.id === project.id) ??
        false;
      if (!granted) return;
      const list = colleagueSessionQueries[idx]?.data ?? [];
      for (const session of list) {
        if (session.project_id === project.id) {
          merged.push({
            hostId: h.host_id,
            hostLabel: h.label,
            ownerEmail: h.owner_email,
            ownHost: false,
            session,
          });
        }
      }
    });
    const nextKey = merged
      .map(
        (m) =>
          `${m.hostId}:${m.session.id}:${m.session.running ? 1 : 0}:${m.session.title ?? ""}:${m.session.last_activity ?? ""}`,
      )
      .join("|");
    if (nextKey !== lastSessionsKeyRef.current) {
      lastSessionsKeyRef.current = nextKey;
      onSessionsChange(merged);
    }
  }, [
    project.id,
    linkedOwnHosts,
    ownSessionQueries,
    connectedColleagueHosts,
    colleagueProjectQueries,
    colleagueSessionQueries,
    pinnedById,
    onSessionsChange,
  ]);

  const finishLinkOwnHost = async (
    host: { id: string; key: string; label: string },
    createLocally: boolean,
  ) => {
    setLinkingHostId(host.id);
    try {
      if (createLocally) {
        await privateProjects.create(host.id, {
          id: project.id,
          name: project.name,
          description: project.description,
          color: project.color ?? null,
        });
      }
      await api.linkProjectHost(
        project.id,
        `${DESCRIPTOR_PREFIX}${host.key}`,
        host.label,
      );
      setPendingAdopt(null);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["project", project.id] }),
        queryClient.invalidateQueries({ queryKey: ["projects-explicit"] }),
        queryClient.invalidateQueries({ queryKey: ["private", host.id] }),
      ]);
      toast(`Linked ${host.label} to ${project.name}.`, "default");
    } catch (err) {
      toast(
        `Could not link ${host.label}: ${(err as Error).message}`,
        "error",
      );
    } finally {
      setLinkingHostId(null);
    }
  };

  const handleLinkOwnHost = async (host: {
    id: string;
    key: string;
    label: string;
  }) => {
    setLinkingHostId(host.id);
    try {
      const existing = await privateProjects.list(host.id);
      const match = existing.find((p) => p.id === project.id);
      if (match) {
        // Never adopt a pre-existing local project silently: show its real
        // local name from the host and ask the owner to confirm explicitly.
        setPendingAdopt({ host, localName: match.name });
        setLinkingHostId(null);
        return;
      }
    } catch (err) {
      toast(
        `Could not check ${host.label}: ${(err as Error).message}`,
        "error",
      );
      setLinkingHostId(null);
      return;
    }
    await finishLinkOwnHost(host, true);
  };

  const handleUnlinkHost = async (hostId: string, label: string) => {
    setUnlinkingHostId(hostId);
    try {
      await api.unlinkProjectHost(project.id, hostId);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["project", project.id] }),
        queryClient.invalidateQueries({ queryKey: ["projects-explicit"] }),
      ]);
      toast(`Unlinked ${label}.`, "default");
    } catch (err) {
      toast(
        `Could not unlink ${label}: ${(err as Error).message}`,
        "error",
      );
    } finally {
      setUnlinkingHostId(null);
    }
  };

  const handleConnectColleagueHost = async (host: ProjectHost) => {
    setConnectingHostId(host.host_id);
    try {
      // Verify the host_id derived from the descriptor matches the server's
      // claimed host_id so a compromised server cannot substitute a mismatched ID.
      const parsed = await parseDescriptor(host.host_descriptor);
      if (parsed.id !== host.host_id) {
        throw new Error(
          "Host descriptor does not match the advertised host ID.",
        );
      }
      await saveSharedHost(host.host_descriptor, {
        ownerEmail: host.owner_email,
        authMode: "browser-key",
      });
      toast(`Saved connection to ${host.label}.`, "default");
    } catch (err) {
      toast(
        `Could not connect to ${host.label}: ${(err as Error).message}`,
        "error",
      );
    } finally {
      setConnectingHostId(null);
    }
  };

  const handleToggleAgentSearch = async (
    colleagueHost: ProjectHost,
    currentlyEnabled: boolean,
  ) => {
    if (togglingPeerHostId || linkedOwnHosts.length === 0) return;
    setTogglingPeerHostId(colleagueHost.host_id);
    try {
      // Pin the colleague host key the browser already verified and saved in
      // sharedHosts rather than trusting a fresh server-supplied descriptor.
      const saved = sharedById.get(colleagueHost.host_id);
      if (!saved) {
        throw new Error(
          "Connect to this colleague host in your browser before enabling agent search.",
        );
      }
      const verifiedDescriptor = `${DESCRIPTOR_PREFIX}${saved.key}`;
      const parsed = await parseDescriptor(verifiedDescriptor);
      if (parsed.id !== colleagueHost.host_id) {
        throw new Error(
          "Saved host key does not match the linked host ID. Refusing to pin.",
        );
      }
      const cleanLabel =
        colleagueHost.label.trim().slice(0, 64) || colleagueHost.host_id;
      const updated: string[] = [];
      const failed: string[] = [];
      for (const own of linkedOwnHosts) {
        const ownLabel = pinnedById.get(own.host_id)?.label ?? own.label;
        try {
          if (currentlyEnabled) {
            await privateProjects.removePeer(
              own.host_id,
              project.id,
              colleagueHost.host_id,
            );
          } else {
            await privateProjects.addPeer(
              own.host_id,
              project.id,
              verifiedDescriptor,
              cleanLabel,
            );
          }
          updated.push(ownLabel);
          await queryClient.invalidateQueries({
            queryKey: ["private", own.host_id, "project-peers", project.id],
          });
        } catch (err) {
          failed.push(`${ownLabel}: ${(err as Error).message}`);
        }
      }
      if (failed.length > 0) {
        toast(
          updated.length > 0
            ? `Updated ${updated.join(", ")}, but failed on ${failed.join("; ")}.`
            : `Could not update agent search: ${failed.join("; ")}`,
          "error",
        );
      } else {
        toast(
          currentlyEnabled
            ? `Disabled MCP agent search for ${colleagueHost.label}.`
            : `Enabled MCP agent search for ${colleagueHost.label}. Confirm the 6-word agent safety code shown below with ${colleagueHost.owner_email}.`,
          "default",
        );
      }
    } catch (err) {
      toast(
        `Could not update agent search: ${(err as Error).message}`,
        "error",
      );
    } finally {
      setTogglingPeerHostId(null);
    }
  };

  const handleStartSession = async (hostId: string) => {
    if (startingHostId) return;
    setStartingHostId(hostId);
    try {
      const settings = await queryClient.fetchQuery(defaultSettingsQuery());
      const agent = settings.default_agent ?? "claude";
      const { sessionId } = await hostControl.startSession(
        agent,
        undefined,
        hostId,
      );
      const fresh = await waitForLive(
        queryClient,
        hostId,
        (candidate) => candidate === sessionId,
      );
      try {
        await privateProjects.assign(hostId, sessionId, project.id);
        await queryClient.invalidateQueries({
          queryKey: ["shared-project", project.id, "own-host", hostId],
        });
      } catch (assignErr) {
        toast(
          `Session started, but could not assign to project: ${(assignErr as Error).message}`,
          "error",
        );
      }
      if (fresh) {
        onOpenSession(fresh, hostId);
      } else {
        toast("New session requested on your machine.", "default");
      }
    } catch (err) {
      toast((err as Error).message || "Could not start session.", "error");
    } finally {
      setStartingHostId(null);
    }
  };

  if (local.local) return null;

  return (
    <div
      className="space-y-4 rounded-xl border border-border bg-card p-5"
      data-testid="shared-project-hosts"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h2 className="text-sm font-semibold text-foreground">
            Connected machines
          </h2>
          <p className="text-xs text-muted-foreground">
            Link your machines (like a laptop and Coder workspace) to bring
            their private sessions together here. Teammates connect directly to
            each machine after you approve them on that host.
          </p>
        </div>
        {unlinkedOwnHosts.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5">
            {unlinkedOwnHosts.map((host) => (
              <Button
                key={host.id}
                type="button"
                size="sm"
                variant="outline"
                disabled={linkingHostId === host.id}
                onClick={() => void handleLinkOwnHost(host)}
              >
                {linkingHostId === host.id
                  ? `Linking ${host.label}…`
                  : `Link ${host.label}`}
              </Button>
            ))}
          </div>
        )}
      </div>

      {pendingAdopt && (
        <div
          role="alert"
          data-testid="confirm-adopt-local-project"
          className="space-y-2 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-foreground"
        >
          <p>
            A local project named{" "}
            <strong className="font-semibold">“{pendingAdopt.localName}”</strong>{" "}
            already exists with this ID on{" "}
            <strong className="font-semibold">{pendingAdopt.host.label}</strong>.
            Linking will connect that existing local project (and any grants
            already on it) to this shared project.
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="button"
              size="sm"
              disabled={linkingHostId === pendingAdopt.host.id}
              onClick={() => void finishLinkOwnHost(pendingAdopt.host, false)}
            >
              {linkingHostId === pendingAdopt.host.id
                ? "Linking…"
                : "Confirm & link"}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => setPendingAdopt(null)}
            >
              Cancel
            </Button>
          </div>
        </div>
      )}

      {needsBrowserKey && registration.data === false && (
        <BrowserKeyPrompt inline />
      )}

      {hosts.length === 0 ? (
        <p className="text-xs text-muted-foreground">
          No machines linked yet.
          {unlinkedOwnHosts.length > 0
            ? " Click a machine button above to contribute private sessions from your host."
            : " Pair a machine under Settings to link private sessions to this project."}
        </p>
      ) : (
        <ul className="space-y-2.5">
          {linkedOwnHosts.map((host, idx) => {
            const own = pinnedById.get(host.host_id);
            const q = ownSessionQueries[idx];
            const locked =
              q?.error instanceof HostControlError &&
              q.error.code === "locked";
            const label = own?.label ?? host.label;
            return (
              <li
                key={host.host_id}
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/70 bg-background/40 px-3 py-2.5"
              >
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="truncate text-sm font-medium text-foreground">
                      {label}
                    </span>
                    <Badge variant="outline">Your machine</Badge>
                    {q?.isError && !locked && (
                      <Badge variant="outline" className="text-destructive">
                        Offline
                      </Badge>
                    )}
                  </div>
                  <p className="text-xs text-muted-foreground">
                    Sessions you assign to this project on {label} appear below
                    automatically.
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  {locked ? (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={unlockingHostId === host.host_id}
                      onClick={() => {
                        setUnlockingHostId(host.host_id);
                        void unlockAgain(host.host_id)
                          .then(
                            () => q?.refetch(),
                            (e: Error) => toast(e.message, "error"),
                          )
                          .finally(() => setUnlockingHostId(null));
                      }}
                    >
                      {unlockingHostId === host.host_id
                        ? "Unlocking…"
                        : "Unlock"}
                    </Button>
                  ) : (
                    <>
                      <Button
                        type="button"
                        size="sm"
                        disabled={startingHostId === host.host_id}
                        onClick={() => void handleStartSession(host.host_id)}
                      >
                        {startingHostId === host.host_id
                          ? "Starting…"
                          : "New session"}
                      </Button>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={() => setManageHostId(host.host_id)}
                      >
                        Manage host access
                      </Button>
                    </>
                  )}
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    disabled={unlinkingHostId === host.host_id}
                    onClick={() => void handleUnlinkHost(host.host_id, label)}
                  >
                    Unlink
                  </Button>
                </div>
              </li>
            );
          })}

          {colleagueHosts.map((host) => {
            const connected = sharedById.has(host.host_id);
            const connIdx = connectedColleagueHosts.findIndex(
              (h) => h.host_id === host.host_id,
            );
            const probeQ =
              connIdx >= 0 ? colleagueProjectQueries[connIdx] : undefined;
            const sessQ =
              connIdx >= 0 ? colleagueSessionQueries[connIdx] : undefined;
            const granted =
              probeQ?.data?.some((p) => p.id === project.id) ?? false;
            const err = probeQ?.error ?? sessQ?.error;
            const locked =
              err instanceof HostControlError && err.code === "locked";
            const offline =
              err instanceof HostControlError &&
              (err.code === "offline" ||
                (err.code === "transport" &&
                  /offline|not connected|unavailable \(503\)/i.test(
                    err.message,
                  )));

            const savedColleague = sharedById.get(host.host_id);
            const agentSearchEnabled =
              linkedOwnHosts.length > 0 &&
              linkedOwnHosts.some((own) =>
                pinnedPeerIdsByOwnHost.get(own.host_id)?.has(host.host_id),
              );

            return (
              <ColleagueHostRow
                key={host.host_id}
                host={host}
                pinnedHostKey={savedColleague?.key ?? null}
                ownAgentKeys={ownAgentKeys}
                connected={connected}
                granted={granted}
                isLoading={!!probeQ?.isLoading}
                locked={locked}
                offline={offline}
                errorMessage={
                  err instanceof Error && !locked && !offline
                    ? err.message
                    : null
                }
                browserPubRaw={browserKeyQuery.data?.publicRaw ?? null}
                canUnlink={isOwner}
                canToggleAgentSearch={
                  connected && granted && linkedOwnHosts.length > 0
                }
                agentSearchEnabled={agentSearchEnabled}
                togglingAgentSearch={togglingPeerHostId === host.host_id}
                connecting={connectingHostId === host.host_id}
                unlinking={unlinkingHostId === host.host_id}
                unlocking={unlockingHostId === host.host_id}
                onConnect={() => void handleConnectColleagueHost(host)}
                onToggleAgentSearch={() =>
                  void handleToggleAgentSearch(host, agentSearchEnabled)
                }
                onUnlock={() => {
                  setUnlockingHostId(host.host_id);
                  void unlockAgain(host.host_id)
                    .then(
                      () => Promise.all([probeQ?.refetch(), sessQ?.refetch()]),
                      (e: Error) => toast(e.message, "error"),
                    )
                    .finally(() => setUnlockingHostId(null));
                }}
                onRetry={() =>
                  void Promise.all([probeQ?.refetch(), sessQ?.refetch()])
                }
                onUnlink={() => void handleUnlinkHost(host.host_id, host.label)}
              />
            );
          })}
        </ul>
      )}

      {manageHostId && (
        <ProjectShareDialog
          hostId={manageHostId}
          projectId={project.id}
          projectName={
            localProjectNameByHostId.get(manageHostId) ?? project.name
          }
          open={true}
          onOpenChange={(open) => {
            if (!open) setManageHostId(null);
          }}
        />
      )}
    </div>
  );
}

function ColleagueHostRow({
  host,
  pinnedHostKey,
  ownAgentKeys,
  connected,
  granted,
  isLoading,
  locked,
  offline,
  errorMessage,
  browserPubRaw,
  canUnlink,
  canToggleAgentSearch,
  agentSearchEnabled,
  togglingAgentSearch,
  connecting,
  unlinking,
  unlocking,
  onConnect,
  onToggleAgentSearch,
  onUnlock,
  onRetry,
  onUnlink,
}: {
  host: ProjectHost;
  pinnedHostKey: string | null;
  ownAgentKeys: Array<{ hostId: string; label: string; publicKey: string }>;
  connected: boolean;
  granted: boolean;
  isLoading: boolean;
  locked: boolean;
  offline: boolean;
  errorMessage: string | null;
  browserPubRaw: Uint8Array | null;
  canUnlink: boolean;
  canToggleAgentSearch: boolean;
  agentSearchEnabled: boolean;
  togglingAgentSearch: boolean;
  connecting: boolean;
  unlinking: boolean;
  unlocking: boolean;
  onConnect: () => void;
  onToggleAgentSearch: () => void;
  onUnlock: () => void;
  onRetry: () => void;
  onUnlink: () => void;
}) {
  const codeQuery = useQuery({
    queryKey: [
      "shared-project-host-code",
      host.host_descriptor,
      browserPubRaw ? toBase64(browserPubRaw) : null,
    ],
    queryFn: async () => {
      const parsed = await parseDescriptor(host.host_descriptor);
      return shareCode(parsed.key, toBase64(browserPubRaw!));
    },
    enabled: connected && !granted && !offline && !locked && !!browserPubRaw,
    staleTime: Infinity,
  });

  const agentCodesQuery = useQuery({
    queryKey: [
      "shared-project-agent-codes",
      pinnedHostKey,
      ownAgentKeys.map((k) => `${k.hostId}:${k.publicKey}`).join(","),
    ],
    queryFn: async () => {
      if (!pinnedHostKey) return [];
      const rows = await Promise.all(
        ownAgentKeys.map(async (k) => ({
          hostId: k.hostId,
          label: k.label,
          code: await shareCode(pinnedHostKey, k.publicKey),
        })),
      );
      return rows;
    },
    enabled:
      agentSearchEnabled && !!pinnedHostKey && ownAgentKeys.length > 0,
    staleTime: Infinity,
  });

  return (
    <li className="space-y-2 rounded-lg border border-border/70 bg-background/40 px-3 py-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <span className="truncate text-sm font-medium text-foreground">
              {host.label}
            </span>
            <Badge variant="outline">linked by {host.owner_email}</Badge>
            {connected && granted && (
              <Badge variant="outline" className="text-emerald-400">
                Connected
              </Badge>
            )}
            {agentSearchEnabled && (
              <Badge variant="outline">Agent search on</Badge>
            )}
            {connected && offline && <Badge variant="outline">Offline</Badge>}
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          {canToggleAgentSearch && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={togglingAgentSearch}
              onClick={onToggleAgentSearch}
            >
              {togglingAgentSearch
                ? "Updating…"
                : agentSearchEnabled
                  ? "Disable agent search"
                  : "Enable agent search"}
            </Button>
          )}
          {!connected ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={connecting}
              onClick={onConnect}
            >
              {connecting ? "Connecting…" : "Connect"}
            </Button>
          ) : locked ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={unlocking}
              onClick={onUnlock}
            >
              {unlocking ? "Unlocking…" : "Unlock with passkey"}
            </Button>
          ) : offline || errorMessage ? (
            <Button type="button" size="sm" variant="outline" onClick={onRetry}>
              Retry
            </Button>
          ) : null}
          {canUnlink && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={unlinking}
              onClick={onUnlink}
            >
              Unlink
            </Button>
          )}
        </div>
      </div>

      {connected && !isLoading && !granted && !offline && !locked && (
        <div className="rounded-md border border-border/60 bg-background/60 px-2.5 py-2 text-xs text-muted-foreground">
          {errorMessage ? (
            <p className="text-destructive">{errorMessage}</p>
          ) : (
            <>
              <p>
                Waiting for the host owner to approve your browser on{" "}
                <span className="font-medium text-foreground">
                  {host.label}
                </span>
                . First time sharing on this browser? Match this 6-word safety
                code:
              </p>
              <div
                className="mt-1 font-mono text-xs font-semibold text-foreground"
                data-testid={`colleague-host-code-${host.host_id}`}
              >
                {codeQuery.data ?? "Computing code…"}
              </div>
            </>
          )}
        </div>
      )}
      {agentSearchEnabled &&
        agentCodesQuery.data &&
        agentCodesQuery.data.length > 0 && (
          <div
            className="rounded-md border border-border/60 bg-background/60 px-2.5 py-2 text-xs text-muted-foreground"
            data-testid={`colleague-agent-code-${host.host_id}`}
          >
            <p>
              To let your coding agents search{" "}
              <span className="font-medium text-foreground">{host.label}</span>{" "}
              (read-only), ask{" "}
              <span className="font-medium text-foreground">
                {host.owner_email}
              </span>{" "}
              to approve your machine’s coding agent key in their Share dialog
              and confirm this 6-word safety code:
            </p>
            <div className="mt-1.5 space-y-1">
              {agentCodesQuery.data.map((row) => (
                <div
                  key={row.hostId}
                  className="flex flex-wrap items-center gap-2"
                >
                  <span className="text-muted-foreground">{row.label}:</span>
                  <span className="font-mono font-semibold text-foreground">
                    {row.code}
                  </span>
                </div>
              ))}
            </div>
          </div>
        )}
    </li>
  );
}
