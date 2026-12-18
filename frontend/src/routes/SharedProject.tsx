import * as React from "react";
import {
  Link,
  Navigate,
  useLocation,
  useNavigate,
  useParams,
  useSearchParams,
} from "react-router-dom";
import { useQuery } from "@tanstack/react-query";
import { hostControl, HostControlError, unlockAgain } from "@/lib/hostControl";
import { isPinned, pairedHost } from "@/lib/hostPairing";
import {
  saveSharedHost,
  sharedHost,
  type SharedHost,
} from "@/lib/sharedHosts";
import { listSessions } from "@/lib/privateChannel";
import { privateProjects } from "@/lib/privateProjects";
import { toBase64 } from "@/lib/hostAuth";
import { shareCode } from "@/lib/pairCode";
import { useBrowserPublication } from "@/lib/browserPublication";
import { useLocalHost } from "@/lib/localHost";
import { parseSharedLink, type ParsedSharedLink } from "@/routes/SharedSession";
import { BrowserKeyPrompt } from "@/components/BrowserKeyPrompt";
import { AgentBadge } from "@/components/AgentBadge";
import { LiveBadge } from "@/components/LiveBadge";
import { ProjectDot } from "@/components/ProjectColorPicker";
import { privateSessionTitle } from "@/components/PrivateSessionCard";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { EmptyState, Spinner } from "@/components/states";
import { ALL_AGENTS } from "@/lib/types";
import { humanizeTime, shortProject } from "@/lib/utils";

const POLL_MS = 4000;

interface ResolvedHost {
  id: string;
  key: string;
  label: string;
  ownerEmail?: string;
  ownPaired?: boolean;
}

function parseActivity(value: string | null): number {
  return value ? Date.parse(value) || 0 : 0;
}

export function SharedProject() {
  const { id = "" } = useParams<{ id: string }>();
  const location = useLocation();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const local = useLocalHost();
  const stateTitle =
    typeof (location.state as { title?: unknown } | null)?.title === "string"
      ? (location.state as { title: string }).title
      : null;
  const [linkTitle, setLinkTitle] = React.useState<string | null>(stateTitle);
  const [invalidLink, setInvalidLink] = React.useState(false);
  const [pendingConfirm, setPendingConfirm] =
    React.useState<ParsedSharedLink | null>(null);
  const [resolvedHost, setResolvedHost] = React.useState<ResolvedHost | null>(
    null,
  );
  const [parsing, setParsing] = React.useState(true);
  const [unlocking, setUnlocking] = React.useState(false);
  const [unlockError, setUnlockError] = React.useState<string | null>(null);

  const paramHostId = searchParams.get("host");

  React.useEffect(() => {
    let cancelled = false;
    setInvalidLink(false);
    setPendingConfirm(null);
    setUnlockError(null);
    setLinkTitle(stateTitle);
    setParsing(true);
    void (async () => {
      if (location.hash) {
        const parsed = await parseSharedLink(location.hash);
        if (cancelled) return;
        if (!parsed) {
          setResolvedHost(null);
          setInvalidLink(true);
          setParsing(false);
          return;
        }
        setLinkTitle(parsed.title);
        const ownPaired = pairedHost(parsed.host.id);
        if (ownPaired && isPinned(ownPaired)) {
          setResolvedHost({
            id: ownPaired.id,
            key: ownPaired.key,
            label: ownPaired.label,
            ownPaired: true,
          });
          setParsing(false);
          navigate(
            `/projects/private/${encodeURIComponent(ownPaired.id)}/${encodeURIComponent(id)}`,
            { replace: true },
          );
          return;
        }
        const existingShared = sharedHost(parsed.host.id);
        if (existingShared) {
          setResolvedHost({
            id: existingShared.id,
            key: existingShared.key,
            label: existingShared.label,
            ownerEmail: existingShared.ownerEmail,
          });
          setParsing(false);
          navigate(
            `/shared/project/${encodeURIComponent(id)}?host=${encodeURIComponent(parsed.host.id)}`,
            { replace: true, state: { title: parsed.title } },
          );
          return;
        }
        setResolvedHost(null);
        setPendingConfirm(parsed);
        setParsing(false);
        return;
      }
      if (paramHostId) {
        const ownPaired = pairedHost(paramHostId);
        if (ownPaired && isPinned(ownPaired)) {
          setResolvedHost({
            id: ownPaired.id,
            key: ownPaired.key,
            label: ownPaired.label,
            ownPaired: true,
          });
          setParsing(false);
          navigate(
            `/projects/private/${encodeURIComponent(ownPaired.id)}/${encodeURIComponent(id)}`,
            { replace: true },
          );
          return;
        }
        const shared = sharedHost(paramHostId);
        if (shared) {
          setResolvedHost({
            id: shared.id,
            key: shared.key,
            label: shared.label,
            ownerEmail: shared.ownerEmail,
          });
        } else {
          setResolvedHost(null);
        }
      } else {
        setResolvedHost(null);
      }
      setParsing(false);
    })();
    return () => {
      cancelled = true;
    };
  }, [id, location.hash, paramHostId, navigate, stateTitle]);

  const confirmAndConnect = async () => {
    if (!pendingConfirm) return;
    const confirmed = pendingConfirm;
    const saved: SharedHost = await saveSharedHost(confirmed.descriptor, {
      ownerEmail: confirmed.from,
      authMode: "browser-key",
    });
    setPendingConfirm(null);
    setResolvedHost({
      id: saved.id,
      key: saved.key,
      label: saved.label,
      ownerEmail: saved.ownerEmail,
    });
    navigate(
      `/shared/project/${encodeURIComponent(id)}?host=${encodeURIComponent(saved.id)}`,
      { replace: true, state: { title: confirmed.title } },
    );
  };

  const { key: browserKeyQuery, registration } = useBrowserPublication(
    !local.local && !!resolvedHost && !resolvedHost.ownPaired,
  );
  const safetyCodeQuery = useQuery({
    queryKey: [
      "shared-project-code",
      resolvedHost?.key,
      browserKeyQuery.data?.kid,
    ],
    queryFn: () =>
      shareCode(resolvedHost!.key, toBase64(browserKeyQuery.data!.publicRaw)),
    enabled: !!resolvedHost?.key && !!browserKeyQuery.data,
    staleTime: Infinity,
  });

  const projectsProbe = useQuery({
    queryKey: ["shared-project-probe", resolvedHost?.id, id],
    queryFn: async () => {
      const hostId = resolvedHost!.id;
      const shared = await privateProjects.listShared(hostId);
      if (shared.some((project) => project.id === id)) return shared;

      // An already-enrolled owner can open the link through existing owner
      // access. The host authorizes this listing before returning any projects.
      const owned = await privateProjects.list(hostId).catch(() => []);
      return owned.filter((project) => project.id === id);
    },
    enabled:
      !parsing &&
      !invalidLink &&
      !pendingConfirm &&
      !!resolvedHost &&
      !resolvedHost.ownPaired &&
      !!id,
    retry: false,
    refetchInterval: (query) => {
      const err = query.state.error;
      if (
        err instanceof HostControlError &&
        (err.code === "untrusted" || err.code === "locked")
      ) {
        return false;
      }
      const found = query.state.data?.some((p) => p.id === id) ?? false;
      return found ? 10_000 : POLL_MS;
    },
  });

  const project = projectsProbe.data?.find((p) => p.id === id) ?? null;

  const sessionsQuery = useQuery({
    queryKey: ["shared-project-sessions", resolvedHost?.id, id],
    queryFn: () =>
      hostControl.privateRead(
        resolvedHost!.id,
        (channel) => listSessions(channel),
        { allowUnlock: false },
      ),
    enabled: !!resolvedHost && !!project,
    retry: false,
    refetchInterval: 10_000,
  });

  if (local.local) {
    return <Navigate replace to="/projects" />;
  }

  if (parsing) {
    return <Spinner label="Checking shared project link…" />;
  }

  if (invalidLink) {
    return (
      <div className="mx-auto max-w-lg space-y-4 rounded-xl border border-border bg-card p-5">
        <h1 className="text-lg font-semibold">Invalid share link</h1>
        <p className="text-sm text-muted-foreground">
          This shared project link is incomplete or malformed. Ask the project
          owner to copy a fresh share link.
        </p>
        <Link to="/projects" className="text-sm text-primary hover:underline">
          ← Back to projects
        </Link>
      </div>
    );
  }

  if (pendingConfirm) {
    const sender = pendingConfirm.from ?? "a teammate";
    return (
      <div
        className="mx-auto max-w-lg space-y-4 rounded-xl border border-border bg-card p-5"
        data-testid="shared-project-confirm"
      >
        <h1 className="text-lg font-semibold">
          {pendingConfirm.title
            ? `Open “${pendingConfirm.title}”?`
            : "Open shared project?"}
        </h1>
        <p className="text-sm text-muted-foreground">
          <span className="font-medium text-foreground">{sender}</span> shared a
          private project from their machine. Connecting saves their machine
          under <span className="font-medium text-foreground">Shared hosts</span>{" "}
          (separate from your own machines) and connects directly to their host.
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <Button type="button" onClick={() => void confirmAndConnect()}>
            Connect to shared project
          </Button>
          <Link
            to="/projects"
            className="px-2 py-1.5 text-sm text-muted-foreground hover:text-foreground"
          >
            Cancel
          </Link>
        </div>
      </div>
    );
  }

  if (!resolvedHost) {
    return (
      <div className="mx-auto max-w-lg space-y-4 rounded-xl border border-border bg-card p-5">
        <h1 className="text-lg font-semibold">Shared host not found</h1>
        <p className="text-sm text-muted-foreground">
          This browser does not know which host owns this shared project. Ask
          the owner to send you the full share link.
        </p>
        <Link to="/projects" className="text-sm text-primary hover:underline">
          ← Back to projects
        </Link>
      </div>
    );
  }

  const probeErr = projectsProbe.error ?? sessionsQuery.error;
  const locked =
    probeErr instanceof HostControlError && probeErr.code === "locked";
  const untrusted =
    probeErr instanceof HostControlError && probeErr.code === "untrusted";
  const offline =
    probeErr instanceof HostControlError &&
    (probeErr.code === "offline" ||
      (probeErr.code === "transport" &&
        /offline|not connected|unavailable \(503\)/i.test(probeErr.message)));

  if (untrusted) {
    return (
      <div className="mx-auto max-w-lg space-y-4 rounded-xl border border-destructive/40 bg-card p-5">
        <h1 className="text-lg font-semibold text-destructive">
          Host signature mismatch
        </h1>
        <p className="text-sm text-muted-foreground">
          The machine answering for{" "}
          <span className="font-medium text-foreground">
            {resolvedHost.label}
          </span>{" "}
          did not match the saved host key. Do not continue unless the owner
          re-created their host.
        </p>
        <Link to="/projects" className="text-sm text-primary hover:underline">
          ← Back to projects
        </Link>
      </div>
    );
  }

  if (locked) {
    return (
      <div className="mx-auto max-w-lg space-y-4 rounded-xl border border-border bg-card p-5">
        <h1 className="text-lg font-semibold">Unlock shared host</h1>
        <p className="text-sm text-muted-foreground">
          Your passkey unlock for{" "}
          <span className="font-medium text-foreground">
            {resolvedHost.label}
          </span>{" "}
          has expired.
        </p>
        {unlockError && (
          <p role="alert" className="text-xs text-destructive">
            {unlockError}
          </p>
        )}
        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            disabled={unlocking}
            onClick={() => {
              setUnlocking(true);
              setUnlockError(null);
              void unlockAgain(resolvedHost.id)
                .then(
                  () => projectsProbe.refetch(),
                  (e: Error) => setUnlockError(e.message),
                )
                .finally(() => setUnlocking(false));
            }}
          >
            {unlocking ? "Unlocking…" : "Unlock with passkey"}
          </Button>
          <Link
            to="/projects"
            className="px-2 py-1.5 text-sm text-muted-foreground hover:text-foreground"
          >
            Back to projects
          </Link>
        </div>
      </div>
    );
  }

  if (offline) {
    return (
      <div className="mx-auto max-w-lg space-y-4 rounded-xl border border-border bg-card p-5">
        <h1 className="text-lg font-semibold">
          {linkTitle ? `${linkTitle} — host offline` : "Host is offline"}
        </h1>
        <p className="text-sm text-muted-foreground">
          <span className="font-medium text-foreground">
            {resolvedHost.label}
          </span>{" "}
          is offline right now. This page will reconnect automatically once
          their host is back online.
        </p>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            variant="outline"
            onClick={() => void projectsProbe.refetch()}
          >
            Retry now
          </Button>
          <Link to="/projects" className="text-sm text-primary hover:underline">
            ← Back to projects
          </Link>
        </div>
      </div>
    );
  }

  if (!project) {
    const needsPublish = registration.data === false;
    return (
      <div
        className="mx-auto max-w-lg space-y-4"
        data-testid="shared-project-waiting"
      >
        {needsPublish && <BrowserKeyPrompt inline />}

        <div className="space-y-3 rounded-xl border border-border bg-card p-5">
          <h1 className="text-lg font-semibold">
            {linkTitle
              ? `Waiting for access to “${linkTitle}”`
              : "Waiting for project access"}
          </h1>
          <p className="text-sm text-muted-foreground">
            Connected to{" "}
            <span className="font-medium text-foreground">
              {resolvedHost.label}
            </span>
            . Ask the owner to share this project with you. If it’s your first
            time sharing on this browser, confirm this 6-word safety code matches
            on their screen:
          </p>
          <div className="rounded-lg border border-border bg-background/70 px-3.5 py-2.5">
            <div className="text-[11px] uppercase tracking-wider text-muted-foreground">
              Safety code
            </div>
            <div
              className="mt-1 font-mono text-base font-semibold tracking-wide text-foreground"
              data-testid="shared-project-code"
            >
              {safetyCodeQuery.data ?? "Computing code…"}
            </div>
          </div>
          <div className="flex items-center justify-between pt-1 text-xs text-muted-foreground">
            <span>Checking automatically every few seconds…</span>
            <Link to="/projects" className="text-primary hover:underline">
              ← Back to projects
            </Link>
          </div>
        </div>
      </div>
    );
  }

  const members = (sessionsQuery.data ?? []).filter(
    (s) => s.project_id === project.id,
  );
  const activeSessions = members
    .filter((s) => s.running)
    .sort(
      (a, b) =>
        parseActivity(b.last_activity) - parseActivity(a.last_activity) ||
        a.id.localeCompare(b.id),
    );
  const stoppedSessions = members
    .filter((s) => !s.running)
    .sort(
      (a, b) =>
        parseActivity(b.last_activity) - parseActivity(a.last_activity) ||
        a.id.localeCompare(b.id),
    );

  return (
    <div className="space-y-5" data-testid="shared-project-detail">
      <div>
        <Link
          to="/projects"
          className="text-xs text-muted-foreground transition-colors hover:text-foreground"
        >
          ← Back to projects
        </Link>
      </div>

      <div className="rounded-xl border border-border bg-card p-5">
        <div className="flex flex-wrap items-center gap-2">
          <ProjectDot color={project.color} className="size-3" />
          <h1 className="text-xl font-semibold leading-snug tracking-tight">
            {project.name}
          </h1>
          <Badge variant="outline">Shared with you</Badge>
          <Badge variant="outline" title={resolvedHost.label}>
            {resolvedHost.ownerEmail ?? resolvedHost.label}
          </Badge>
        </div>
        {project.description && (
          <p className="mt-1.5 whitespace-pre-wrap text-sm text-muted-foreground">
            {project.description}
          </p>
        )}
        <div className="mt-3 text-xs text-muted-foreground">
          {activeSessions.length} active ·{" "}
          {sessionsQuery.isLoading ? project.session_count : members.length}{" "}
          session
          {(sessionsQuery.isLoading ? project.session_count : members.length) ===
          1
            ? ""
            : "s"}{" "}
          · direct from {resolvedHost.ownerEmail ?? resolvedHost.label}
        </div>
      </div>

      {sessionsQuery.isLoading ? (
        <Spinner label="Loading shared project sessions…" />
      ) : sessionsQuery.isError ? (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-destructive/40 bg-card p-4 text-sm text-destructive"
          data-testid="shared-project-sessions-error"
        >
          <span>
            Could not load sessions:{" "}
            {sessionsQuery.error instanceof Error
              ? sessionsQuery.error.message
              : "Host unavailable."}
          </span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={() => void sessionsQuery.refetch()}
          >
            Retry
          </Button>
        </div>
      ) : members.length === 0 ? (
        <EmptyState
          title="No sessions in this project yet"
          message="Sessions the owner adds to this project will appear here automatically."
        />
      ) : (
        <div className="space-y-5">
          {activeSessions.length > 0 && (
            <section className="space-y-2.5">
              <h2 className="text-xs font-medium uppercase tracking-wider text-muted-foreground">
                Active ({activeSessions.length})
              </h2>
              <ul className="space-y-2">
                {activeSessions.map((session) => (
                  <li key={session.id}>
                    <Link
                      to={`/private/${encodeURIComponent(session.id)}?host=${encodeURIComponent(resolvedHost.id)}`}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border bg-card px-4 py-3 transition-colors hover:bg-accent"
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <LiveBadge />
                        <AgentBadge
                          agent={ALL_AGENTS.find((a) => a === session.agent)}
                        />
                        <span className="truncate font-medium text-foreground">
                          {privateSessionTitle(session)}
                        </span>
                      </span>
                      <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                        {session.cwd && <span>{shortProject(session.cwd)}</span>}
                        {session.last_activity && (
                          <span>{humanizeTime(session.last_activity)}</span>
                        )}
                      </span>
                    </Link>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {stoppedSessions.length > 0 && (
            <section className="space-y-2.5">
              <h2 className="text-xs font-medium uppercase tracking-wider text-muted-foreground">
                Recent ({stoppedSessions.length})
              </h2>
              <ul className="space-y-2">
                {stoppedSessions.map((session) => (
                  <li key={session.id}>
                    <Link
                      to={`/private/${encodeURIComponent(session.id)}?host=${encodeURIComponent(resolvedHost.id)}`}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border bg-card px-4 py-3 transition-colors hover:bg-accent"
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <AgentBadge
                          agent={ALL_AGENTS.find((a) => a === session.agent)}
                        />
                        <span className="truncate font-medium text-foreground">
                          {privateSessionTitle(session)}
                        </span>
                      </span>
                      <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                        {session.cwd && <span>{shortProject(session.cwd)}</span>}
                        {session.last_activity && (
                          <span>{humanizeTime(session.last_activity)}</span>
                        )}
                      </span>
                    </Link>
                  </li>
                ))}
              </ul>
            </section>
          )}
        </div>
      )}
    </div>
  );
}
