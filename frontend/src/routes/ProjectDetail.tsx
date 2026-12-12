import * as React from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api";
import { useAuth, useRedirectOnUnauthorized } from "@/lib/useAuth";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { VisibilityBadge } from "@/components/VisibilityBadge";
import { ChatPanel } from "@/components/ChatPanel";
import { ErrorState, Spinner } from "@/components/states";
import { ProjectColorPicker, ProjectDot } from "@/components/ProjectColorPicker";
import { AgentBadge } from "@/components/AgentBadge";
import { LiveBadge } from "@/components/LiveBadge";
import { privateSessionTitle } from "@/components/PrivateSessionCard";
import {
  SharedProjectHosts,
  type LinkedHostSession,
} from "@/components/SharedProjectHosts";
import { useToast } from "@/components/ui/toast";
import { humanizeTime, shortProject } from "@/lib/utils";
import {
  ALL_AGENTS,
  type ProjectColor,
  type ProjectRole,
  type Visibility,
} from "@/lib/types";

function parseActivity(value: string | null): number {
  return value ? Date.parse(value) || 0 : 0;
}

export function ProjectDetail() {
  const { id = "" } = useParams();
  // Key by project id so switching projects always resets edit drafts and hostSessions.
  return <ProjectDetailContent key={id} id={id} />;
}

function ProjectDetailContent({ id }: { id: string }) {
  const { user } = useAuth();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { toast } = useToast();

  const { data, isLoading, isError, error, refetch } = useQuery({
    queryKey: ["project", id],
    queryFn: () => api.getProject(id),
    enabled: !!id,
  });

  useRedirectOnUnauthorized(error);

  const [editing, setEditing] = React.useState(false);
  const [name, setName] = React.useState("");
  const [description, setDescription] = React.useState("");
  const [color, setColor] = React.useState<ProjectColor | null>(null);
  const [visibility, setVisibility] = React.useState<Visibility>("restricted");

  const [newMemberEmail, setNewMemberEmail] = React.useState("");
  const [newMemberRole, setNewMemberRole] =
    React.useState<ProjectRole>("member");
  const [hostSessions, setHostSessions] = React.useState<LinkedHostSession[]>(
    [],
  );

  React.useEffect(() => {
    if (data && !editing) {
      setName(data.project.name);
      setDescription(data.project.description ?? "");
      setColor(data.project.color ?? null);
      setVisibility(data.project.visibility ?? "organization");
    }
  }, [data, editing]);

  const rename = useMutation({
    mutationFn: (patch: {
      name: string;
      description?: string;
      color?: ProjectColor | null;
      visibility?: Visibility;
    }) => api.updateProject(id, patch),
    onSuccess: () => {
      setEditing(false);
      queryClient.invalidateQueries({ queryKey: ["project", id] });
      queryClient.invalidateQueries({ queryKey: ["projects-explicit"] });
    },
    onError: (err: Error) =>
      toast(`Could not update project: ${err.message}`, "error"),
  });

  const remove = useMutation({
    mutationFn: () => api.deleteProject(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["projects-explicit"] });
      navigate("/projects", { replace: true });
    },
    onError: (err: Error) =>
      toast(`Could not delete project: ${err.message}`, "error"),
  });

  const addMember = useMutation({
    mutationFn: (input: { email: string; role: ProjectRole }) =>
      api.addProjectMember(id, input.email, input.role),
    onSuccess: () => {
      setNewMemberEmail("");
      setNewMemberRole("member");
      queryClient.invalidateQueries({ queryKey: ["project", id] });
    },
    onError: (err: Error) =>
      toast(`Could not add member: ${err.message}`, "error"),
  });

  const setMemberRole = useMutation({
    mutationFn: (input: { email: string; role: ProjectRole }) =>
      api.setProjectMemberRole(id, input.email, input.role),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ["project", id] });
    },
    onError: (err: Error) =>
      toast(`Could not update role: ${err.message}`, "error"),
  });

  const removeMember = useMutation({
    mutationFn: (email: string) => api.removeProjectMember(id, email),
    onSuccess: (_res, removedEmail) => {
      queryClient.invalidateQueries({ queryKey: ["project", id] });
      queryClient.invalidateQueries({ queryKey: ["projects-explicit"] });
      if (
        user?.email &&
        removedEmail.toLowerCase() === user.email.toLowerCase()
      ) {
        navigate("/projects", { replace: true });
      } else {
        toast(
          `Removed ${removedEmail} from project. If you granted them access on a linked machine, revoke it under Manage host access.`,
          "default",
        );
      }
    },
    onError: (err: Error) =>
      toast(`Could not remove member: ${err.message}`, "error"),
  });

  const handleOpenSession = React.useCallback(
    (sessionId: string, hostId: string) => {
      const params = new URLSearchParams({ host: hostId });
      navigate(`/private/${encodeURIComponent(sessionId)}?${params}`, {
        state: { fitNewSession: sessionId },
      });
    },
    [navigate],
  );

  if (isLoading) return <Spinner label="Loading project…" />;
  if (isError || !data)
    return (
      <div className="space-y-4">
        <BackLink />
        <ErrorState
          title="Could not load project"
          message={(error as Error)?.message}
          onRetry={() => refetch()}
        />
      </div>
    );

  const { project, sessions } = data;
  const members = data.members ?? [];
  const hosts = data.hosts ?? [];
  const isOwner =
    !user ||
    data.viewer_role === "owner" ||
    (data.viewer_role === undefined &&
      (project.owner_email == null ||
        project.owner_email.toLowerCase() === user.email.toLowerCase()));
  const ownerCount = members.filter((m) => m.role === "owner").length;
  const currentUserMember = user
    ? members.find((m) => m.email.toLowerCase() === user.email.toLowerCase())
    : null;

  const sortedHostSessions = [...hostSessions].sort((a, b) => {
    if (a.session.running !== b.session.running) {
      return a.session.running ? -1 : 1;
    }
    return (
      parseActivity(b.session.last_activity) -
        parseActivity(a.session.last_activity) ||
      a.session.id.localeCompare(b.session.id)
    );
  });
  const liveSessionIds = new Set(sortedHostSessions.map((s) => s.session.id));
  const serverOnlySessions = sessions.filter((s) => !liveSessionIds.has(s.id));
  const totalSessions = sortedHostSessions.length + serverOnlySessions.length;

  return (
    <div className="space-y-5">
      <BackLink />

      <div className="rounded-xl border border-border bg-card p-5">
        <div className="flex flex-wrap items-start justify-between gap-3">
          {editing ? (
            <form
              className="flex flex-1 flex-col gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                const trimmed = name.trim();
                if (trimmed) {
                  const desc = description.trim();
                  const colorChanged = color !== (project.color ?? null);
                  rename.mutate({
                    name: trimmed,
                    description: desc || undefined,
                    ...(colorChanged || color !== null ? { color } : {}),
                    ...(project.visibility !== undefined ? { visibility } : {}),
                  });
                }
              }}
            >
              <div className="flex items-center gap-2">
                <Input
                  aria-label="Project name"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  className="flex-1"
                />
                <Button
                  type="submit"
                  size="sm"
                  disabled={rename.isPending || !name.trim()}
                >
                  {rename.isPending ? "Saving…" : "Save"}
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    setName(project.name);
                    setDescription(project.description ?? "");
                    setColor(project.color ?? null);
                    setVisibility(project.visibility ?? "organization");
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
              <div className="flex flex-wrap items-center justify-between gap-2">
                <ProjectColorPicker
                  value={color}
                  onChange={setColor}
                  disabled={rename.isPending}
                />
                <div
                  role="group"
                  aria-label="Edit project visibility"
                  className="inline-flex rounded-md border border-border p-0.5 text-xs"
                >
                  <button
                    type="button"
                    aria-pressed={visibility === "restricted"}
                    className={`rounded px-2.5 py-1 ${
                      visibility === "restricted"
                        ? "bg-accent font-medium text-foreground"
                        : "text-muted-foreground"
                    }`}
                    onClick={() => setVisibility("restricted")}
                  >
                    Invite-only
                  </button>
                  <button
                    type="button"
                    aria-pressed={visibility === "organization"}
                    className={`rounded px-2.5 py-1 ${
                      visibility === "organization"
                        ? "bg-accent font-medium text-foreground"
                        : "text-muted-foreground"
                    }`}
                    onClick={() => setVisibility("organization")}
                  >
                    Organization
                  </button>
                </div>
              </div>
            </form>
          ) : (
            <div className="flex flex-1 flex-wrap items-start justify-between gap-3">
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  {project.color && (
                    <ProjectDot color={project.color} className="size-3" />
                  )}
                  <h1 className="text-xl font-semibold leading-snug tracking-tight">
                    {project.name}
                  </h1>
                  {project.visibility && (
                    <Badge variant="outline">
                      {project.visibility === "restricted"
                        ? "Invite-only"
                        : "Organization"}
                    </Badge>
                  )}
                </div>
                {project.description && (
                  <p className="mt-1 whitespace-pre-wrap text-sm text-muted-foreground">
                    {project.description}
                  </p>
                )}
              </div>
              <div className="flex items-center gap-2">
                {!isOwner && currentUserMember && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={removeMember.isPending}
                    onClick={() => removeMember.mutate(currentUserMember.email)}
                  >
                    Leave project
                  </Button>
                )}
                {isOwner && (
                  <>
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
                      onClick={() => remove.mutate()}
                      disabled={remove.isPending}
                    >
                      Delete
                    </Button>
                  </>
                )}
              </div>
            </div>
          )}
        </div>
        <div className="mt-3 text-xs text-muted-foreground">
          {totalSessions} session{totalSessions === 1 ? "" : "s"}
          {hosts.length > 0 && (
            <>
              {" "}
              · {hosts.length} machine{hosts.length === 1 ? "" : "s"}
            </>
          )}{" "}
          · created {humanizeTime(project.created_at)}
        </div>
      </div>

      {(members.length > 0 || isOwner) && (
        <div
          className="space-y-3 rounded-xl border border-border bg-card p-5"
          data-testid="shared-project-members"
        >
          <div>
            <h2 className="text-sm font-semibold text-foreground">Members</h2>
            <p className="text-xs text-muted-foreground">
              Owners can edit the project and manage members. Members can link
              their own machines and contribute sessions.
            </p>
          </div>

          {isOwner && (
            <form
              className="flex flex-wrap items-center gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                const email = newMemberEmail.trim().toLowerCase();
                if (email) {
                  addMember.mutate({ email, role: newMemberRole });
                }
              }}
            >
              <Input
                aria-label="Add member email"
                type="email"
                placeholder="teammate@company.com"
                value={newMemberEmail}
                onChange={(e) => setNewMemberEmail(e.target.value)}
                className="min-w-48 flex-1"
              />
              <select
                aria-label="New member role"
                value={newMemberRole}
                onChange={(e) =>
                  setNewMemberRole(e.target.value as ProjectRole)
                }
                className="h-9 rounded-md border border-input bg-background px-2.5 text-sm text-foreground"
              >
                <option value="member">Member</option>
                <option value="owner">Owner</option>
              </select>
              <Button
                type="submit"
                size="sm"
                disabled={addMember.isPending || !newMemberEmail.trim()}
              >
                {addMember.isPending ? "Adding…" : "Add member"}
              </Button>
            </form>
          )}

          {members.length > 0 && (
            <ul className="space-y-1.5">
              {members.map((m) => {
                const isLastOwner = m.role === "owner" && ownerCount <= 1;
                return (
                  <li
                    key={m.email}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/70 bg-background/40 px-3 py-2 text-sm"
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <span className="truncate text-foreground">
                        {m.email}
                      </span>
                      <Badge variant="outline">
                        {m.role === "owner" ? "Owner" : "Member"}
                      </Badge>
                    </span>
                    {isOwner && (
                      <div className="flex items-center gap-1.5">
                        {m.role === "member" ? (
                          <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            disabled={setMemberRole.isPending}
                            onClick={() =>
                              setMemberRole.mutate({
                                email: m.email,
                                role: "owner",
                              })
                            }
                          >
                            Promote to owner
                          </Button>
                        ) : (
                          <Button
                            type="button"
                            size="sm"
                            variant="outline"
                            disabled={isLastOwner || setMemberRole.isPending}
                            title={
                              isLastOwner
                                ? "A project must keep at least one owner."
                                : undefined
                            }
                            onClick={() =>
                              setMemberRole.mutate({
                                email: m.email,
                                role: "member",
                              })
                            }
                          >
                            Demote to member
                          </Button>
                        )}
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={isLastOwner || removeMember.isPending}
                          title={
                            isLastOwner
                              ? "A project must keep at least one owner."
                              : undefined
                          }
                          onClick={() => removeMember.mutate(m.email)}
                        >
                          Remove
                        </Button>
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}

      <SharedProjectHosts
        project={project}
        hosts={hosts}
        isOwner={isOwner}
        onSessionsChange={setHostSessions}
        onOpenSession={handleOpenSession}
      />

      <div className="rounded-xl border border-border bg-card p-5">
        <h2 className="text-sm font-semibold text-foreground">Sessions</h2>
        {totalSessions === 0 ? (
          <p className="mt-3 text-xs text-muted-foreground">
            No sessions yet. Link a machine above to contribute private
            sessions, or open an uploaded session and assign it to this project.
          </p>
        ) : (
          <ul className="mt-3 space-y-2" data-testid="combined-project-sessions">
            {sortedHostSessions.map((item) => (
              <li key={`${item.hostId}:${item.session.id}`}>
                <Link
                  to={`/private/${encodeURIComponent(item.session.id)}?host=${encodeURIComponent(item.hostId)}`}
                  className="flex items-center justify-between gap-3 rounded-lg border border-border/70 px-3 py-2 text-sm transition-colors hover:bg-accent"
                >
                  <span className="flex min-w-0 items-center gap-2">
                    {item.session.running && <LiveBadge />}
                    <AgentBadge
                      agent={ALL_AGENTS.find((a) => a === item.session.agent)}
                    />
                    <span className="truncate text-foreground">
                      {privateSessionTitle(item.session)}
                    </span>
                  </span>
                  <span className="flex shrink-0 items-center gap-2">
                    {item.session.cwd && (
                      <span
                        className="hidden font-mono text-xs text-muted-foreground sm:inline"
                        title={item.session.cwd}
                      >
                        {shortProject(item.session.cwd)}
                      </span>
                    )}
                    <Badge variant="outline">
                      {item.ownHost
                        ? item.hostLabel
                        : `External · ${item.ownerEmail ?? item.hostLabel}`}
                    </Badge>
                  </span>
                </Link>
              </li>
            ))}
            {serverOnlySessions.map((s) => (
              <li key={s.id}>
                <Link
                  to={`/sessions/${encodeURIComponent(s.id)}`}
                  className="flex items-center justify-between gap-3 rounded-lg border border-border/70 px-3 py-2 text-sm transition-colors hover:bg-accent"
                >
                  <span className="truncate text-foreground">{s.title}</span>
                  <span className="flex shrink-0 items-center gap-2">
                    {s.git_branch && (
                      <Badge variant="branch" className="py-0">
                        ⎇ {s.git_branch}
                      </Badge>
                    )}
                    {s.project_path && (
                      <span
                        className="hidden font-mono text-xs text-muted-foreground sm:inline"
                        title={s.project_path}
                      >
                        {shortProject(s.project_path)}
                      </span>
                    )}
                    <VisibilityBadge visibility={s.visibility} />
                  </span>
                </Link>
              </li>
            ))}
          </ul>
        )}
      </div>

      <ChatPanel parent={{ kind: "project", id: project.id }} />
    </div>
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
