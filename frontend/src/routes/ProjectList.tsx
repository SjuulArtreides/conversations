import * as React from "react";
import { Link } from "react-router-dom";
import {
  useMutation,
  useQueries,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { api } from "@/lib/api";
import { useRedirectOnUnauthorized } from "@/lib/useAuth";
import { isPinned, usePairedHosts } from "@/lib/hostPairing";
import { useSharedHosts } from "@/lib/sharedHosts";
import { useActiveHost } from "@/lib/useActiveHost";
import { LOCAL_HOST_ID, useLocalHost } from "@/lib/localHost";
import { privateProjects } from "@/lib/privateProjects";
import { hostControl, HostControlError, unlockAgain } from "@/lib/hostControl";
import { listSessions } from "@/lib/privateChannel";
import { filterClosing, privateScope } from "@/lib/pendingClose";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { EmptyState, ErrorState, Spinner } from "@/components/states";
import { useToast } from "@/components/ui/toast";
import { ProjectColorPicker, ProjectDot } from "@/components/ProjectColorPicker";
import { humanizeTime } from "@/lib/utils";
import type { Project, ProjectColor } from "@/lib/types";

interface HostTarget {
  id: string;
  label: string;
}

export function ProjectList() {
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const local = useLocalHost();
  const { hosts } = usePairedHosts();
  const allSharedHosts = useSharedHosts();
  const activeHostId = useActiveHost();

  const privateHosts: HostTarget[] = React.useMemo(() => {
    if (local.local) {
      return [{ id: LOCAL_HOST_ID, label: "This machine" }];
    }
    return hosts
      .filter(isPinned)
      .map((host) => ({ id: host.id, label: host.label }));
  }, [local.local, hosts]);

  const colleagueSharedHosts = React.useMemo(() => {
    if (local.local) return [];
    const ownIds = new Set(hosts.filter(isPinned).map((h) => h.id));
    return allSharedHosts.filter((h) => !ownIds.has(h.id));
  }, [local.local, hosts, allSharedHosts]);

  const [privateName, setPrivateName] = React.useState("");
  const [privateDescription, setPrivateDescription] = React.useState("");
  const [privateColor, setPrivateColor] = React.useState<ProjectColor | null>(
    null,
  );
  const [selectedHostId, setSelectedHostId] = React.useState<string>("");
  const [unlockingHost, setUnlockingHost] = React.useState<string | null>(null);

  const effectiveTargetHostId = React.useMemo(() => {
    if (privateHosts.some((h) => h.id === selectedHostId)) {
      return selectedHostId;
    }
    if (activeHostId && privateHosts.some((h) => h.id === activeHostId)) {
      return activeHostId;
    }
    return privateHosts[0]?.id ?? "";
  }, [privateHosts, selectedHostId, activeHostId]);

  const privateProjectQueries = useQueries({
    queries: privateHosts.map((host) => ({
      queryKey: ["private", host.id, "projects"] as const,
      queryFn: () => privateProjects.list(host.id),
      retry: false,
    })),
  });

  const sharedHostProjectQueries = useQueries({
    queries: colleagueSharedHosts.map((host) => ({
      queryKey: ["shared-host", host.id, "projects"] as const,
      queryFn: () => privateProjects.listShared(host.id),
      retry: false,
    })),
  });

  const activeSessionQueries = useQueries({
    queries: privateHosts.map((host) => ({
      queryKey: ["private", host.id, "active-sessions"] as const,
      queryFn: async () => {
        const list = await hostControl.privateRead(
          host.id,
          (channel) => listSessions(channel, { runningOnly: true }),
          { allowUnlock: false },
        );
        return filterClosing(privateScope(host.id), list);
      },
      retry: false,
      staleTime: 10_000,
    })),
  });

  const createPrivate = useMutation({
    mutationFn: (input: {
      hostId: string;
      name: string;
      description?: string;
      color: ProjectColor | null;
    }) =>
      privateProjects.create(input.hostId, {
        name: input.name,
        description: input.description,
        color: input.color,
      }),
    onSuccess: (_project, variables) => {
      setPrivateName("");
      setPrivateDescription("");
      setPrivateColor(null);
      queryClient.invalidateQueries({
        queryKey: ["private", variables.hostId, "projects"],
      });
    },
    onError: (err: Error) =>
      toast(`Could not create private project: ${err.message}`, "error"),
  });

  const [name, setName] = React.useState("");
  const [description, setDescription] = React.useState("");
  const [sharedColor, setSharedColor] = React.useState<ProjectColor | null>(
    null,
  );
  const [sharedVisibility, setSharedVisibility] = React.useState<
    "restricted" | "organization"
  >("restricted");

  const { data, isLoading, isError, error, refetch } = useQuery({
    queryKey: ["projects-explicit"],
    queryFn: api.projects,
    enabled: !local.local,
  });

  useRedirectOnUnauthorized(error);

  const createShared = useMutation({
    mutationFn: (input: {
      name: string;
      description?: string;
      color?: ProjectColor | null;
      visibility?: "restricted" | "organization";
    }) =>
      input.visibility === "organization"
        ? api.createProject(
            input.name,
            input.description,
            input.color ?? null,
            input.visibility,
          )
        : input.color
          ? api.createProject(input.name, input.description, input.color)
          : api.createProject(input.name, input.description),
    onSuccess: () => {
      setName("");
      setDescription("");
      setSharedColor(null);
      setSharedVisibility("restricted");
      queryClient.invalidateQueries({ queryKey: ["projects-explicit"] });
    },
    onError: (err: Error) =>
      toast(`Could not create project: ${err.message}`, "error"),
  });

  const activeCountsByHostAndProject = React.useMemo(() => {
    const counts = new Map<string, number>();
    privateHosts.forEach((host, idx) => {
      const sessions = activeSessionQueries[idx]?.data ?? [];
      for (const session of sessions) {
        if (session.running && session.project_id) {
          const key = `${host.id}:${session.project_id}`;
          counts.set(key, (counts.get(key) ?? 0) + 1);
        }
      }
    });
    return counts;
  }, [privateHosts, activeSessionQueries]);

  const serverProjectIds = React.useMemo(
    () => new Set((data ?? []).map((p) => p.id)),
    [data],
  );

  // Dedupe: any local project on one of your paired hosts whose UUID matches a
  // server shared project is already joined into that shared project card, so
  // hide the duplicate local card and surface its machine badges + active count
  // on the unified shared project card instead.
  const linkedLocalByServerProject = React.useMemo(() => {
    const map = new Map<
      string,
      { hosts: string[]; activeCount: number; localSessionCount: number }
    >();
    privateHosts.forEach((host, idx) => {
      const projects = privateProjectQueries[idx]?.data ?? [];
      for (const project of projects) {
        if (!serverProjectIds.has(project.id)) continue;
        const entry = map.get(project.id) ?? {
          hosts: [],
          activeCount: 0,
          localSessionCount: 0,
        };
        if (!entry.hosts.includes(host.label)) {
          entry.hosts.push(host.label);
        }
        entry.activeCount +=
          activeCountsByHostAndProject.get(`${host.id}:${project.id}`) ?? 0;
        entry.localSessionCount += project.session_count;
        map.set(project.id, entry);
      }
    });
    return map;
  }, [
    privateHosts,
    privateProjectQueries,
    serverProjectIds,
    activeCountsByHostAndProject,
  ]);

  const combinedPrivateProjects = React.useMemo(() => {
    const items: Array<{ host: HostTarget; project: Project }> = [];
    privateHosts.forEach((host, idx) => {
      const projects = privateProjectQueries[idx]?.data ?? [];
      for (const project of projects) {
        if (!local.local && serverProjectIds.has(project.id)) continue;
        items.push({ host, project });
      }
    });
    items.sort(
      (a, b) =>
        (Date.parse(b.project.updated_at) || 0) -
          (Date.parse(a.project.updated_at) || 0) ||
        a.project.name.localeCompare(b.project.name),
    );
    return items;
  }, [privateHosts, privateProjectQueries, local.local, serverProjectIds]);

  const combinedSharedWithMeProjects = React.useMemo(() => {
    const items: Array<{
      host: { id: string; label: string; ownerEmail?: string };
      project: Project;
    }> = [];
    colleagueSharedHosts.forEach((host, idx) => {
      const projects = sharedHostProjectQueries[idx]?.data ?? [];
      for (const project of projects) {
        items.push({ host, project });
      }
    });
    items.sort(
      (a, b) =>
        (Date.parse(b.project.updated_at) || 0) -
          (Date.parse(a.project.updated_at) || 0) ||
        a.project.name.localeCompare(b.project.name),
    );
    return items;
  }, [colleagueSharedHosts, sharedHostProjectQueries]);

  const lockedSharedHosts = colleagueSharedHosts
    .map((host, idx) => ({ host, query: sharedHostProjectQueries[idx] }))
    .filter(
      ({ query }) =>
        query?.error instanceof HostControlError &&
        query.error.code === "locked",
    );

  const hostErrors = privateHosts
    .map((host, idx) => ({
      host,
      query: privateProjectQueries[idx],
      sessionsQuery: activeSessionQueries[idx],
    }))
    .filter((entry) => entry.query?.isError);

  const privateLoading =
    privateHosts.length > 0 &&
    combinedPrivateProjects.length === 0 &&
    privateProjectQueries.some((q) => q.isLoading);

  const showHostBadges = !local.local && privateHosts.length > 1;

  return (
    <div className="space-y-8">
      <div>
        <h1 className="text-xl font-semibold tracking-tight">Projects</h1>
        <p className="text-sm text-muted-foreground">
          Group sessions by workstream. Private projects stay on your host;
          shared projects live on the server.
        </p>
      </div>

      {privateHosts.length > 0 && (
        <section className="space-y-4" data-testid="private-projects-section">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="text-base font-semibold tracking-tight">
                Private projects
              </h2>
              <p className="text-xs text-muted-foreground">
                Stored on your host{privateHosts.length > 1 ? "s" : ""} and
                synced only over your private connection.
              </p>
            </div>
          </div>

          <form
            className="flex flex-col gap-2.5 rounded-xl border border-border bg-card/50 p-4"
            onSubmit={(e) => {
              e.preventDefault();
              const trimmed = privateName.trim();
              if (trimmed && effectiveTargetHostId) {
                const desc = privateDescription.trim();
                createPrivate.mutate({
                  hostId: effectiveTargetHostId,
                  name: trimmed,
                  description: desc || undefined,
                  color: privateColor,
                });
              }
            }}
          >
            <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
              <Input
                aria-label="New private project name"
                placeholder="New private project name…"
                value={privateName}
                onChange={(e) => setPrivateName(e.target.value)}
                className="flex-1"
              />
              {showHostBadges && (
                <select
                  aria-label="Host for new private project"
                  value={effectiveTargetHostId}
                  onChange={(e) => setSelectedHostId(e.target.value)}
                  className="h-9 rounded-md border border-input bg-card px-2.5 text-sm text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring"
                >
                  {privateHosts.map((host) => (
                    <option key={host.id} value={host.id}>
                      {host.label}
                    </option>
                  ))}
                </select>
              )}
              <Button
                type="submit"
                disabled={
                  createPrivate.isPending ||
                  !privateName.trim() ||
                  !effectiveTargetHostId
                }
              >
                {createPrivate.isPending
                  ? "Creating…"
                  : "Create private project"}
              </Button>
            </div>
            <textarea
              aria-label="New private project description"
              placeholder="Description (optional)…"
              value={privateDescription}
              onChange={(e) => setPrivateDescription(e.target.value)}
              rows={2}
              className="flex w-full rounded-md border border-input bg-card/60 px-3 py-2 text-sm shadow-xs transition-colors placeholder:text-muted-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background disabled:cursor-not-allowed disabled:opacity-50"
            />
            <ProjectColorPicker
              value={privateColor}
              onChange={setPrivateColor}
              disabled={createPrivate.isPending}
            />
          </form>

          {hostErrors.map(({ host, query, sessionsQuery }) => {
            const err = query.error;
            const locked =
              err instanceof HostControlError && err.code === "locked";
            return (
              <div
                key={host.id}
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-card px-3.5 py-2.5 text-xs text-muted-foreground"
              >
                <span>
                  <strong className="text-foreground">{host.label}:</strong>{" "}
                  {(err as Error)?.message ?? "Host unavailable."}
                </span>
                {locked ? (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={unlockingHost === host.id}
                    onClick={() => {
                      setUnlockingHost(host.id);
                      void unlockAgain(host.id)
                        .then(
                          () =>
                            Promise.all([
                              query.refetch(),
                              sessionsQuery?.refetch(),
                            ]),
                          (e: Error) => toast(e.message, "error"),
                        )
                        .finally(() => setUnlockingHost(null));
                    }}
                  >
                    {unlockingHost === host.id
                      ? "Unlocking…"
                      : "Unlock with passkey"}
                  </Button>
                ) : (
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() =>
                      void Promise.all([
                        query.refetch(),
                        sessionsQuery?.refetch(),
                      ])
                    }
                  >
                    Retry
                  </Button>
                )}
              </div>
            );
          })}

          {privateLoading ? (
            <Spinner label="Loading private projects…" />
          ) : combinedPrivateProjects.length === 0 ? (
            hostErrors.length === 0 && (
              <EmptyState
                title="No private projects yet"
                message="Create a private project above, then assign sessions to it."
              />
            )
          ) : (
            <ul className="grid items-start gap-3 sm:grid-cols-2">
              {combinedPrivateProjects.map(({ host, project }) => {
                const activeCount =
                  activeCountsByHostAndProject.get(
                    `${host.id}:${project.id}`,
                  ) ?? 0;
                return (
                  <li key={`${host.id}:${project.id}`}>
                    <Link
                      to={`/projects/private/${encodeURIComponent(host.id)}/${encodeURIComponent(project.id)}`}
                      className="block rounded-xl border border-border bg-card p-4 transition-colors hover:bg-accent"
                    >
                      <div className="flex items-center justify-between gap-3">
                        <span className="flex min-w-0 items-center gap-2">
                          <ProjectDot color={project.color} />
                          <span className="truncate font-medium text-foreground">
                            {project.name}
                          </span>
                          <Badge variant="outline" className="shrink-0">
                            Private
                          </Badge>
                          {showHostBadges && (
                            <Badge
                              variant="outline"
                              className="max-w-28 shrink-0 truncate"
                              title={host.label}
                            >
                              {host.label}
                            </Badge>
                          )}
                        </span>
                        <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                          {activeCount > 0 && (
                            <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 font-medium text-emerald-400">
                              <span
                                aria-hidden
                                className="size-1.5 rounded-full bg-emerald-400"
                              />
                              {activeCount} active
                            </span>
                          )}
                          <span>
                            {project.session_count} session
                            {project.session_count === 1 ? "" : "s"}
                          </span>
                        </span>
                      </div>
                      {project.description && (
                        <p className="mt-1.5 line-clamp-2 text-xs text-muted-foreground">
                          {project.description}
                        </p>
                      )}
                      <div className="mt-1.5 text-xs text-muted-foreground">
                        updated {humanizeTime(project.updated_at)}
                      </div>
                    </Link>
                  </li>
                );
              })}
            </ul>
          )}
        </section>
      )}

      {!local.local &&
        (combinedSharedWithMeProjects.length > 0 ||
          lockedSharedHosts.length > 0) && (
          <section
            className="space-y-4"
            data-testid="shared-with-me-projects-section"
          >
            <div>
              <h2 className="text-base font-semibold tracking-tight">
                Shared with me
              </h2>
              <p className="text-xs text-muted-foreground">
                Private projects teammates shared directly from their machines.
              </p>
            </div>

            {lockedSharedHosts.map(({ host, query }) => (
              <div
                key={host.id}
                role="alert"
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-card px-3.5 py-2.5 text-xs text-muted-foreground"
              >
                <span>
                  <strong className="text-foreground">
                    {host.ownerEmail ?? host.label}:
                  </strong>{" "}
                  Passkey unlock expired.
                </span>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={unlockingHost === host.id}
                  onClick={() => {
                    setUnlockingHost(host.id);
                    void unlockAgain(host.id)
                      .then(
                        () => query.refetch(),
                        (e: Error) => toast(e.message, "error"),
                      )
                      .finally(() => setUnlockingHost(null));
                  }}
                >
                  {unlockingHost === host.id
                    ? "Unlocking…"
                    : "Unlock with passkey"}
                </Button>
              </div>
            ))}

            {combinedSharedWithMeProjects.length > 0 && (
              <ul className="grid items-start gap-3 sm:grid-cols-2">
                {combinedSharedWithMeProjects.map(({ host, project }) => (
                  <li key={`${host.id}:${project.id}`}>
                    <Link
                      to={`/shared/project/${encodeURIComponent(project.id)}?host=${encodeURIComponent(host.id)}`}
                      className="block rounded-xl border border-border bg-card p-4 transition-colors hover:bg-accent"
                    >
                      <div className="flex items-center justify-between gap-3">
                        <span className="flex min-w-0 items-center gap-2">
                          <ProjectDot color={project.color} />
                          <span className="truncate font-medium text-foreground">
                            {project.name}
                          </span>
                          <Badge variant="outline" className="shrink-0">
                            Shared
                          </Badge>
                          <Badge
                            variant="outline"
                            className="max-w-36 shrink-0 truncate"
                            title={host.ownerEmail ?? host.label}
                          >
                            {host.ownerEmail ?? host.label}
                          </Badge>
                        </span>
                        <span className="shrink-0 text-xs text-muted-foreground">
                          {project.session_count} session
                          {project.session_count === 1 ? "" : "s"}
                        </span>
                      </div>
                      {project.description && (
                        <p className="mt-1.5 line-clamp-2 text-xs text-muted-foreground">
                          {project.description}
                        </p>
                      )}
                      <div className="mt-1.5 text-xs text-muted-foreground">
                        updated {humanizeTime(project.updated_at)}
                      </div>
                    </Link>
                  </li>
                ))}
              </ul>
            )}
          </section>
        )}

      {!local.local && (
        <section className="space-y-4" data-testid="shared-projects-section">
          <div>
            <h2 className="text-base font-semibold tracking-tight">
              Shared projects
            </h2>
            <p className="text-xs text-muted-foreground">
              Server-stored projects for uploaded or shared sessions and project
              chats.
            </p>
          </div>

          <form
            className="flex flex-col gap-2.5"
            onSubmit={(e) => {
              e.preventDefault();
              const trimmed = name.trim();
              if (trimmed) {
                const desc = description.trim();
                createShared.mutate({
                  name: trimmed,
                  description: desc || undefined,
                  color: sharedColor,
                  visibility: sharedVisibility,
                });
              }
            }}
          >
            <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
              <Input
                aria-label="New project name"
                placeholder="New project name…"
                value={name}
                onChange={(e) => setName(e.target.value)}
                className="flex-1"
              />
              <Button
                type="submit"
                disabled={createShared.isPending || !name.trim()}
              >
                {createShared.isPending ? "Creating…" : "Create project"}
              </Button>
            </div>
            <textarea
              aria-label="New project description"
              placeholder="Description (optional)…"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              rows={2}
              className="flex w-full rounded-md border border-input bg-card/60 px-3 py-2 text-sm shadow-xs transition-colors placeholder:text-muted-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background disabled:cursor-not-allowed disabled:opacity-50"
            />
            <div className="flex flex-wrap items-center justify-between gap-2">
              <ProjectColorPicker
                value={sharedColor}
                onChange={setSharedColor}
                disabled={createShared.isPending}
              />
              <div
                role="group"
                aria-label="Project visibility"
                className="inline-flex rounded-md border border-border p-0.5 text-xs"
              >
                <button
                  type="button"
                  aria-pressed={sharedVisibility === "restricted"}
                  className={`rounded px-2.5 py-1 ${
                    sharedVisibility === "restricted"
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground"
                  }`}
                  onClick={() => setSharedVisibility("restricted")}
                >
                  Invite-only
                </button>
                <button
                  type="button"
                  aria-pressed={sharedVisibility === "organization"}
                  className={`rounded px-2.5 py-1 ${
                    sharedVisibility === "organization"
                      ? "bg-accent font-medium text-foreground"
                      : "text-muted-foreground"
                  }`}
                  onClick={() => setSharedVisibility("organization")}
                >
                  Organization
                </button>
              </div>
            </div>
          </form>

          {isLoading ? (
            <Spinner label="Loading projects…" />
          ) : isError ? (
            <ErrorState
              message={(error as Error)?.message}
              onRetry={() => refetch()}
            />
          ) : (data ?? []).length === 0 ? (
            <EmptyState
              title="No shared projects yet"
              message="Create a project above, then assign sessions to it."
            />
          ) : (
            <ul className="grid items-start gap-3 sm:grid-cols-2">
              {data!.map((p) => {
                const linkedLocal = linkedLocalByServerProject.get(p.id);
                const totalSessions =
                  p.session_count + (linkedLocal?.localSessionCount ?? 0);
                return (
                  <li key={p.id}>
                    <Link
                      to={`/projects/${encodeURIComponent(p.id)}`}
                      className="block rounded-xl border border-border bg-card p-4 transition-colors hover:bg-accent"
                    >
                      <div className="flex items-center justify-between gap-3">
                        <span className="flex min-w-0 flex-wrap items-center gap-1.5">
                          {p.color && <ProjectDot color={p.color} />}
                          <span className="truncate font-medium text-foreground">
                            {p.name}
                          </span>
                          {p.visibility && (
                            <Badge variant="outline" className="shrink-0">
                              {p.visibility === "restricted"
                                ? "Invite-only"
                                : "Org"}
                            </Badge>
                          )}
                          {linkedLocal?.hosts.map((label) => (
                            <Badge
                              key={label}
                              variant="outline"
                              className="max-w-28 shrink-0 truncate"
                              title={label}
                            >
                              {label}
                            </Badge>
                          ))}
                        </span>
                        <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                          {linkedLocal && linkedLocal.activeCount > 0 && (
                            <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 font-medium text-emerald-400">
                              <span
                                aria-hidden
                                className="size-1.5 rounded-full bg-emerald-400"
                              />
                              {linkedLocal.activeCount} active
                            </span>
                          )}
                          {typeof p.host_count === "number" &&
                            p.host_count > 0 && (
                              <span>
                                {p.host_count} machine
                                {p.host_count === 1 ? "" : "s"}
                              </span>
                            )}
                          <span>
                            {totalSessions} session
                            {totalSessions === 1 ? "" : "s"}
                          </span>
                        </span>
                      </div>
                      {p.description && (
                        <p className="mt-1.5 line-clamp-2 text-xs text-muted-foreground">
                          {p.description}
                        </p>
                      )}
                      <div className="mt-1.5 text-xs text-muted-foreground">
                        updated {humanizeTime(p.updated_at)}
                      </div>
                    </Link>
                  </li>
                );
              })}
            </ul>
          )}
        </section>
      )}
    </div>
  );
}
