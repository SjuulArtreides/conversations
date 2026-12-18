import * as React from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ApiError } from "@/lib/api";
import { useAuth } from "@/lib/useAuth";
import { privateProjects } from "@/lib/privateProjects";
import { hostControl, HostControlError, unlockAgain } from "@/lib/hostControl";
import { isPinned, usePairedHosts } from "@/lib/hostPairing";
import { LOCAL_HOST_ID, useLocalHost } from "@/lib/localHost";
import { useHostSessions } from "@/routes/PrivateSessions";
import { privateSessionTitle } from "@/components/PrivateSessionCard";
import { AgentBadge } from "@/components/AgentBadge";
import { AgentReadinessIndicator } from "@/components/AgentReadinessIndicator";
import { LiveBadge } from "@/components/LiveBadge";
import { ProjectColorPicker, ProjectDot } from "@/components/ProjectColorPicker";
import { ProjectShareDialog } from "@/components/ProjectShareDialog";
import { defaultSettingsQuery, waitForLive } from "@/components/HostActions";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ErrorState, Spinner } from "@/components/states";
import { useToast } from "@/components/ui/toast";
import { ALL_AGENTS, type ProjectColor } from "@/lib/types";
import { fullTimestamp, humanizeTime, shortProject } from "@/lib/utils";
import {
  hostSupportsSessionProjects,
  type SessionEntry,
} from "@/lib/privateChannel";

function parseActivity(value: string | null): number {
  return value ? Date.parse(value) || 0 : 0;
}

export function PrivateProjectDetail() {
  const { hostId = "", projectId = "" } = useParams();
  // Key by host + project so switching projects resets all local edit/delete/action state.
  return (
    <PrivateProjectDetailContent
      key={`${hostId}:${projectId}`}
      hostId={hostId}
      projectId={projectId}
    />
  );
}

function PrivateProjectDetailContent({
  hostId,
  projectId,
}: {
  hostId: string;
  projectId: string;
}) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const local = useLocalHost();
  const { hosts } = usePairedHosts();

  const pinnedHosts = React.useMemo(() => hosts.filter(isPinned), [hosts]);
  const hostLabel =
    hostId === LOCAL_HOST_ID && local.local
      ? "This machine"
      : pinnedHosts.find((h) => h.id === hostId)?.label ?? hostId;
  const showHostBadge = !local.local && pinnedHosts.length > 1;

  const projectsQuery = useQuery({
    queryKey: ["private", hostId, "projects"],
    queryFn: () => privateProjects.list(hostId),
    enabled: !!hostId,
    retry: false,
  });

  const sessionsQuery = useHostSessions(hostId || null);

  const { user } = useAuth();
  const ownHost = local.local
    ? undefined
    : pinnedHosts.find((h) => h.id === hostId);
  // A shared project keeps this project's id, so it is shared from here only
  // when a visible server project has this id and lists this machine.
  const sharedQuery = useQuery({
    queryKey: ["project", projectId, "linked-host", hostId],
    queryFn: async () => {
      const visible = await api.projects();
      if (!visible.some((p) => p.id === projectId)) return false;
      const detail = await api.getProject(projectId);
      return detail.hosts?.some((h) => h.host_id === hostId) ?? false;
    },
    enabled: !!ownHost && !!user,
    retry: false,
  });
  const alreadyShared = sharedQuery.data === true;

  const project = projectsQuery.data?.find((p) => p.id === projectId) ?? null;

  const [editing, setEditing] = React.useState(false);
  const [name, setName] = React.useState("");
  const [description, setDescription] = React.useState("");
  const [color, setColor] = React.useState<ProjectColor | null>(null);
  const [confirmDelete, setConfirmDelete] = React.useState(false);
  const [shareOpen, setShareOpen] = React.useState(false);
  const [reopeningId, setReopeningId] = React.useState<string | null>(null);
  const [startingSession, setStartingSession] = React.useState(false);
  const [unlocking, setUnlocking] = React.useState(false);
  const [confirmShare, setConfirmShare] = React.useState(false);
  const [makingShared, setMakingShared] = React.useState(false);
  const makingSharedRef = React.useRef(false);

  React.useEffect(() => {
    if (project && !editing) {
      setName(project.name);
      setDescription(project.description ?? "");
      setColor(project.color ?? null);
    }
  }, [project, editing]);

  const update = useMutation({
    mutationFn: (patch: {
      name: string;
      description?: string;
      color: ProjectColor | null;
    }) => privateProjects.update(hostId, projectId, patch),
    onSuccess: async () => {
      setEditing(false);
      await queryClient.invalidateQueries({
        queryKey: ["private", hostId, "projects"],
      });
    },
    onError: (err: Error) =>
      toast(`Could not update project: ${err.message}`, "error"),
  });

  const remove = useMutation({
    mutationFn: () => privateProjects.delete(hostId, projectId),
    onSuccess: async () => {
      setConfirmDelete(false);
      await queryClient.invalidateQueries({ queryKey: ["private", hostId] });
      navigate("/projects", { replace: true });
    },
    onError: (err: Error) =>
      toast(`Could not delete project: ${err.message}`, "error"),
  });

  const unassign = useMutation({
    mutationFn: (sessionId: string) =>
      privateProjects.assign(hostId, sessionId, null),
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ["private", hostId] });
    },
    onError: (err: Error) =>
      toast(`Could not remove session: ${err.message}`, "error"),
  });

  const handleMakeShared = async () => {
    if (!project || !ownHost || !user || makingSharedRef.current) return;
    makingSharedRef.current = true;
    setMakingShared(true);
    let sharedId: string | null = null;
    let failure: string | null = null;
    try {
      const claim = await privateProjects.shareClaim(
        hostId,
        project.id,
        user.email,
      );
      const created = await api.createSharedProject(
        project.name,
        project.description ?? undefined,
        project.color ?? null,
        claim,
        // The server counts characters, up to 64.
        Array.from(ownHost.label).slice(0, 64).join("").trim() || "My machine",
      );
      sharedId = created.id;
    } catch (err) {
      const message = (err as Error).message;
      const status = err instanceof ApiError ? err.status : null;
      if (status === 404 || status === 405) {
        failure =
          "The server is on an older version. Try again after it's updated.";
      } else if (message.startsWith("Your host is on an older version")) {
        failure = message;
      } else if (status === null || status === 409) {
        // A lost reply or a repeat click may mean this account already shared
        // it from this machine: check before reporting a failure.
        const mine = (email: string | null | undefined) =>
          email?.toLowerCase() === user.email.toLowerCase();
        const linked = await api
          .getProject(project.id)
          .then(
            (d) =>
              mine(d.project.owner_email) &&
              (d.hosts?.some(
                (h) => h.host_id === hostId && mine(h.owner_email),
              ) ??
                false),
          )
          .catch(() => false);
        if (linked) sharedId = project.id;
        else
          failure =
            status === 409
              ? message
              : `Could not make ${project.name} shared: ${message}`;
      } else {
        failure = `Could not make ${project.name} shared: ${message}`;
      }
    }
    setConfirmShare(false);
    makingSharedRef.current = false;
    setMakingShared(false);
    if (sharedId === null) {
      toast(failure ?? "Could not make the project shared.", "error");
      return;
    }
    navigate(`/projects/${encodeURIComponent(sharedId)}`);
    void Promise.all([
      queryClient.invalidateQueries({ queryKey: ["projects-explicit"] }),
      queryClient.invalidateQueries({ queryKey: ["project"] }),
    ]);
    toast(
      `${project.name} is now shared. Add members to invite teammates.`,
      "default",
    );
  };

  const handleStartInProject = async () => {
    if (!hostId || startingSession) return;
    setStartingSession(true);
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
        await privateProjects.assign(hostId, sessionId, projectId);
        await queryClient.invalidateQueries({ queryKey: ["private", hostId] });
      } catch (assignErr) {
        toast(
          `Session started, but could not assign to project: ${(assignErr as Error).message}`,
          "error",
        );
      }
      if (fresh) {
        const params = new URLSearchParams({ host: hostId });
        navigate(`/private/${encodeURIComponent(fresh)}?${params}`, {
          state: { fitNewSession: fresh },
        });
      } else {
        toast("New session requested on your host.", "default");
      }
    } catch (err) {
      toast((err as Error).message || "Could not start session.", "error");
    } finally {
      setStartingSession(false);
    }
  };

  const handleReopen = async (session: SessionEntry) => {
    if (!hostId || reopeningId || session.running || session.reopenable === false)
      return;
    setReopeningId(session.id);
    try {
      await hostControl.reopenSession(session.id, hostId);
      const liveId = await waitForLive(
        queryClient,
        hostId,
        (candidate) => candidate === session.id,
      );
      if (liveId) {
        const params = new URLSearchParams({ fullscreen: "1", host: hostId });
        navigate(`/private/${encodeURIComponent(liveId)}?${params}`);
      } else {
        toast(
          "Reopen requested. Check the host if the session does not appear.",
          "default",
        );
      }
    } catch (err) {
      toast((err as Error).message || "Could not reopen session.", "error");
    } finally {
      setReopeningId(null);
    }
  };

  if (projectsQuery.isLoading) {
    return <Spinner label="Loading private project…" />;
  }

  if (projectsQuery.isError) {
    const err = projectsQuery.error;
    const locked = err instanceof HostControlError && err.code === "locked";
    return (
      <div className="space-y-4">
        <BackLink />
        <ErrorState
          title="Could not load private project"
          message={(err as Error)?.message}
          onRetry={locked ? undefined : () => void projectsQuery.refetch()}
        />
        {locked && (
          <Button
            disabled={unlocking}
            onClick={() => {
              setUnlocking(true);
              void unlockAgain(hostId)
                .then(
                  () =>
                    Promise.all([
                      projectsQuery.refetch(),
                      sessionsQuery.refetch(),
                    ]),
                  (e: Error) => toast(e.message, "error"),
                )
                .finally(() => setUnlocking(false));
            }}
          >
            {unlocking ? "Unlocking…" : "Unlock with passkey"}
          </Button>
        )}
      </div>
    );
  }

  if (!project) {
    return (
      <div className="space-y-4">
        <BackLink />
        <ErrorState
          title="Project not found"
          message="This private project does not exist on the selected host."
        />
      </div>
    );
  }

  const allHostSessions = sessionsQuery.data ?? [];
  const members = allHostSessions.filter((s) => s.project_id === project.id);
  const olderHostMissingMembership =
    hostSupportsSessionProjects(hostId) === false;
  const sessionsLoading =
    sessionsQuery.isLoading || sessionsQuery.archiveLoading;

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

  const totalCount =
    olderHostMissingMembership || sessionsLoading || sessionsQuery.isError
      ? project.session_count
      : members.length;

  const sessionsErr = sessionsQuery.error;
  const sessionsLocked =
    sessionsErr instanceof HostControlError && sessionsErr.code === "locked";

  return (
    <div className="space-y-5" data-testid="private-project-detail">
      <BackLink />

      <div className="rounded-xl border border-border bg-card p-5">
        {editing ? (
          <form
            className="flex flex-col gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              const trimmed = name.trim();
              if (trimmed) {
                const desc = description.trim();
                update.mutate({
                  name: trimmed,
                  description: desc || undefined,
                  color,
                });
              }
            }}
          >
            <div className="flex flex-wrap items-center gap-2">
              <Input
                aria-label="Project name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                className="flex-1"
              />
              <Button
                type="submit"
                size="sm"
                disabled={update.isPending || !name.trim()}
              >
                {update.isPending ? "Saving…" : "Save"}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => {
                  setName(project.name);
                  setDescription(project.description ?? "");
                  setColor(project.color ?? null);
                  setEditing(false);
                }}
              >
                Cancel
              </Button>
            </div>
            <textarea
              aria-label="Project description"
              placeholder="Description (optional)…"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              rows={2}
              className="flex w-full rounded-md border border-input bg-card/60 px-3 py-2 text-sm shadow-xs transition-colors placeholder:text-muted-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background disabled:cursor-not-allowed disabled:opacity-50"
            />
            <ProjectColorPicker
              value={color}
              onChange={setColor}
              disabled={update.isPending}
            />
          </form>
        ) : (
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <ProjectDot color={project.color} className="size-3" />
                <h1 className="text-xl font-semibold leading-snug tracking-tight">
                  {project.name}
                </h1>
                <Badge variant="outline">Private</Badge>
                {showHostBadge && (
                  <Badge variant="outline" title={hostLabel}>
                    {hostLabel}
                  </Badge>
                )}
              </div>
              {project.description && (
                <p className="mt-1.5 whitespace-pre-wrap text-sm text-muted-foreground">
                  {project.description}
                </p>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                disabled={startingSession}
                onClick={() => void handleStartInProject()}
              >
                {startingSession ? "Starting…" : "New session in project"}
              </Button>
              <Button
                size="sm"
                variant="outline"
                onClick={() => setShareOpen(true)}
              >
                Share
              </Button>
              {ownHost &&
                user &&
                (alreadyShared ? (
                  <Link
                    to={`/projects/${encodeURIComponent(project.id)}`}
                    className="inline-flex h-8 items-center rounded-md border border-border px-2.5 text-xs font-medium text-foreground transition-colors hover:bg-accent"
                  >
                    Shared project: {project.name}
                  </Link>
                ) : (
                  sharedQuery.isFetched && (
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => setConfirmShare(true)}
                    >
                      Make shared
                    </Button>
                  )
                ))}
              <Button
                size="sm"
                variant="outline"
                onClick={() => setEditing(true)}
              >
                Edit
              </Button>
              <Button
                size="sm"
                variant="ghost"
                className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                onClick={() => setConfirmDelete(true)}
                disabled={remove.isPending}
              >
                Delete
              </Button>
            </div>
          </div>
        )}
        <div className="mt-3 text-xs text-muted-foreground">
          {activeSessions.length} active · {totalCount} session
          {totalCount === 1 ? "" : "s"} · created{" "}
          {humanizeTime(project.created_at)}
        </div>
      </div>

      {sessionsQuery.isError ? (
        <div className="space-y-3">
          <ErrorState
            title="Could not load project sessions"
            message={(sessionsErr as Error)?.message}
            onRetry={
              sessionsLocked ? undefined : () => void sessionsQuery.refetch()
            }
          />
          {sessionsLocked && (
            <Button
              disabled={unlocking}
              onClick={() => {
                setUnlocking(true);
                void unlockAgain(hostId)
                  .then(
                    () =>
                      Promise.all([
                        projectsQuery.refetch(),
                        sessionsQuery.refetch(),
                      ]),
                    (e: Error) => toast(e.message, "error"),
                  )
                  .finally(() => setUnlocking(false));
              }}
            >
              {unlocking ? "Unlocking…" : "Unlock with passkey"}
            </Button>
          )}
        </div>
      ) : olderHostMissingMembership ? (
        <div className="rounded-xl border border-border bg-card p-5 text-sm text-muted-foreground">
          Update Conversations on this host to list member sessions inside this
          project view.
        </div>
      ) : sessionsLoading ? (
        <Spinner label="Loading sessions…" />
      ) : (
        <>
          <section className="rounded-xl border border-border bg-card p-5">
            <div className="flex items-center justify-between gap-2">
              <h2 className="text-sm font-semibold text-foreground">
                Active sessions ({activeSessions.length})
              </h2>
            </div>
            {activeSessions.length === 0 ? (
              <p className="mt-3 text-xs text-muted-foreground">
                No active sessions in this project. Reopen a stopped session
                below or start a new one.
              </p>
            ) : (
              <ul className="mt-3 space-y-2">
                {activeSessions.map((session) => (
                  <SessionRow
                    key={session.id}
                    session={session}
                    hostId={hostId}
                    onRemove={() => unassign.mutate(session.id)}
                    removing={
                      unassign.isPending && unassign.variables === session.id
                    }
                  />
                ))}
              </ul>
            )}
          </section>

          <section className="rounded-xl border border-border bg-card p-5">
            <h2 className="text-sm font-semibold text-foreground">
              Stopped sessions ({stoppedSessions.length})
            </h2>
            {stoppedSessions.length === 0 ? (
              <p className="mt-3 text-xs text-muted-foreground">
                No stopped sessions in this project.
              </p>
            ) : (
              <ul className="mt-3 space-y-2">
                {stoppedSessions.map((session) => (
                  <SessionRow
                    key={session.id}
                    session={session}
                    hostId={hostId}
                    reopening={reopeningId === session.id}
                    onReopen={() => void handleReopen(session)}
                    onRemove={() => unassign.mutate(session.id)}
                    removing={
                      unassign.isPending && unassign.variables === session.id
                    }
                  />
                ))}
              </ul>
            )}
          </section>
        </>
      )}

      <Dialog open={confirmDelete} onOpenChange={setConfirmDelete}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Delete project “{project.name}”?</DialogTitle>
            <DialogDescription>
              Sessions in this project will stay on your host and simply become
              ungrouped.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              disabled={remove.isPending}
              onClick={() => setConfirmDelete(false)}
            >
              Cancel
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={remove.isPending}
              onClick={() => remove.mutate()}
            >
              {remove.isPending ? "Deleting…" : "Delete project"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={confirmShare} onOpenChange={setConfirmShare}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Make {project.name} a shared project?</DialogTitle>
            <DialogDescription>
              Teammates you add as members can link their own machines and start
              sessions in it. Your sessions stay on {ownHost?.label}. The server
              stores the project’s name, description, colour, members and which
              machines are linked. People you’ve already given access to this
              project keep it.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              disabled={makingShared}
              onClick={() => setConfirmShare(false)}
            >
              Cancel
            </Button>
            <Button
              type="button"
              disabled={makingShared}
              onClick={() => void handleMakeShared()}
            >
              {makingShared ? "Sharing…" : "Make shared"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <ProjectShareDialog
        hostId={hostId}
        projectId={project.id}
        projectName={project.name}
        open={shareOpen}
        onOpenChange={setShareOpen}
      />
    </div>
  );
}

function SessionRow({
  session,
  hostId,
  onReopen,
  reopening = false,
  onRemove,
  removing = false,
}: {
  session: SessionEntry;
  hostId: string;
  onReopen?: () => void;
  reopening?: boolean;
  onRemove: () => void;
  removing?: boolean;
}) {
  const agent = ALL_AGENTS.find((a) => a === session.agent);
  const title = privateSessionTitle(session);
  const activity =
    session.last_activity && Number.isFinite(Date.parse(session.last_activity))
      ? session.last_activity
      : null;
  const params = new URLSearchParams({ host: hostId });
  if (session.running) params.set("fullscreen", "1");
  const href = `/private/${encodeURIComponent(session.id)}?${params}`;
  const readOnly = session.reopenable === false;
  const continuation = session.resume_mode === "continuation";
  const migrationPending = session.resume_mode === "migration_pending";

  return (
    <li className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border/70 px-3 py-2.5 text-sm">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <Link
            to={href}
            className="truncate font-medium text-foreground hover:underline"
          >
            {title}
          </Link>
          {session.running && <LiveBadge size="sm" />}
          {session.running && (
            <AgentReadinessIndicator readiness={session.readiness} showLabel />
          )}
        </div>
        <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
          <AgentBadge agent={agent} />
          {agent === "claude" && <Badge variant="outline">Claude</Badge>}
          <span
            className="max-w-full truncate font-mono text-foreground/80"
            title={session.cwd}
          >
            {shortProject(session.cwd)}
          </span>
          <span>·</span>
          <span>
            {session.messages.toLocaleString()}{" "}
            {session.messages === 1 ? "message" : "messages"}
          </span>
          {activity && (
            <>
              <span>·</span>
              <span title={fullTimestamp(activity)}>
                Active {humanizeTime(activity)}
              </span>
            </>
          )}
        </div>
      </div>
      <div className="flex shrink-0 items-center gap-2">
        {session.running ? (
          <Link
            to={href}
            className="inline-flex h-8 items-center rounded-md border border-border px-2.5 text-xs font-medium text-foreground transition-colors hover:bg-accent"
          >
            Open terminal
          </Link>
        ) : (
          <>
            <Link
              to={href}
              className="inline-flex h-8 items-center rounded-md border border-border px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
            >
              Transcript
            </Link>
            {onReopen && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={readOnly || reopening}
                title={
                  readOnly
                    ? "Native agent data is unavailable on this host"
                    : undefined
                }
                onClick={onReopen}
              >
                {reopening
                  ? "Reopening…"
                  : continuation
                    ? "Continue locally"
                    : migrationPending
                      ? "Retry start"
                      : "Reopen"}
              </Button>
            )}
          </>
        )}
        <Button
          type="button"
          size="sm"
          variant="ghost"
          className="text-xs text-muted-foreground hover:text-foreground"
          disabled={removing}
          onClick={onRemove}
          title="Remove from project"
        >
          {removing ? "Removing…" : "Remove"}
        </Button>
      </div>
    </li>
  );
}

function BackLink() {
  return (
    <Link
      to="/projects"
      className="inline-flex items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground"
    >
      ← Back to projects
    </Link>
  );
}
