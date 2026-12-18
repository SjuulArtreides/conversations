import { privateProjects } from "@/lib/privateProjects";
import * as React from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { LIVE_SESSIONS_QUERY_KEY } from "@/lib/useLiveSessions";
import { api } from "@/lib/api";
import { isPinned, usePairedHosts } from "@/lib/hostPairing";
import {
  ensureSharedProjectOnHost,
  ProjectHostLinkRequired,
} from "@/lib/sharedProjects";
import { useAuth } from "@/lib/useAuth";
import { cn } from "@/lib/utils";
import { useToast } from "./ui/toast";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { Button } from "./ui/button";
import { ConfirmProjectHostLink } from "./ConfirmProjectHostLink";
import type { Visibility } from "@/lib/types";
import { ProjectDot } from "./ProjectColorPicker";

interface ProjectAssignProps {
  sessionId: string;
  hostId?: string;
  /** The session's current explicit project, or null. */
  projectId: string | null;
  onSaved?: () => void;
  onCancel?: () => void;
}

/** Choose a project, then save the assignment explicitly. */
export function ProjectAssign({
  sessionId,
  hostId,
  projectId,
  onSaved,
  onCancel,
}: ProjectAssignProps) {
  const [draft, setSelection] = React.useState<string | null | undefined>(
    undefined,
  );
  const selection = draft === undefined ? projectId : draft;
  const [newName, setNewName] = React.useState<string | null>(null);
  const inputId = React.useId();
  const listId = `${inputId}-list`;
  const queryClient = useQueryClient();
  const { toast } = useToast();

  const projectsQuery = useQuery({
    queryKey: hostId ? ["private", hostId, "projects"] : ["projects-explicit"],
    queryFn: () => (hostId ? privateProjects.list(hostId) : api.projects()),
  });

  const { user } = useAuth();
  const { hosts } = usePairedHosts();
  const pairedHost = hosts.filter(isPinned).find((host) => host.id === hostId);
  const [hostLink, setHostLink] =
    React.useState<ProjectHostLinkRequired | null>(null);
  const sharedProjectsQuery = useQuery({
    queryKey: ["projects-explicit", user?.email],
    queryFn: () => api.projects(),
    enabled: !!(user && pairedHost),
  });
  const localProjects = projectsQuery.data ?? [];
  const localIds = new Set(localProjects.map((project) => project.id));
  const sharedProjects = user && pairedHost
    ? (sharedProjectsQuery.data ?? []).filter((project) => !localIds.has(project.id))
    : [];
  const sharedIds = new Set(sharedProjects.map((project) => project.id));

  // Shared query-key invalidation: the session detail carries project_id;
  // project details carry the member list and session_count — refresh both.
  const invalidate = React.useCallback(
    () =>
      hostId
        ? Promise.all([
            queryClient.invalidateQueries({ queryKey: ["private", hostId] }),
            queryClient.invalidateQueries({ queryKey: ["shared-project"] }),
            queryClient.invalidateQueries({ queryKey: ["project"] }),
          ])
        : Promise.all([
            queryClient.invalidateQueries({ queryKey: ["session", sessionId] }),
            queryClient.invalidateQueries({
              queryKey: ["local-session-project", sessionId],
            }),
            queryClient.invalidateQueries({ queryKey: ["sessions"] }),
            queryClient.invalidateQueries({
              queryKey: LIVE_SESSIONS_QUERY_KEY,
            }),
            queryClient.invalidateQueries({ queryKey: ["projects-explicit"] }),
            queryClient.invalidateQueries({ queryKey: ["project"] }),
          ]),
    [queryClient, sessionId, hostId],
  );

  const assign = useMutation({
    mutationFn: async ({
      next,
      approvedVisibility,
    }: {
      next: string | null;
      approvedVisibility?: Visibility;
    }) => {
      if (!hostId) return api.setSessionProject(sessionId, next);
      if (next && sharedIds.has(next) && user && pairedHost) {
        await ensureSharedProjectOnHost(
          next,
          pairedHost,
          user.email,
          approvedVisibility,
        );
      }
      return privateProjects.assign(hostId, sessionId, next);
    },
    onSuccess: async () => {
      setHostLink(null);
      await invalidate();
      setSelection(undefined);
      onSaved?.();
    },
    onError: (err: Error) => {
      if (err instanceof ProjectHostLinkRequired) {
        setHostLink(err);
        return;
      }
      setHostLink(null);
      void invalidate();
      toast(`Could not update project: ${err.message}`, "error");
    },
  });

  const createAndAssign = useMutation({
    mutationFn: async (name: string) => {
      const project = await (hostId
        ? privateProjects.create(hostId, name)
        : api.createProject(name));
      queryClient.invalidateQueries({
        queryKey: hostId
          ? ["private", hostId, "projects"]
          : ["projects-explicit"],
      });
      setSelection(project.id);
      setNewName(null);
      await (hostId
        ? privateProjects.assign(hostId, sessionId, project.id)
        : api.setSessionProject(sessionId, project.id));
      return project;
    },
    onSuccess: async () => {
      await invalidate();
      setSelection(undefined);
      onSaved?.();
    },
    onError: (err: Error) =>
      toast(`Could not create project: ${err.message}`, "error"),
  });

  const projects = [...localProjects, ...sharedProjects];

  const [query, setQuery] = React.useState("");
  const [open, setOpen] = React.useState(false);
  const [pendingName, setPendingName] = React.useState<string | null>(null);
  const blurCloseTimerRef = React.useRef<number | null>(null);

  React.useEffect(() => {
    return () => {
      if (blurCloseTimerRef.current != null) {
        window.clearTimeout(blurCloseTimerRef.current);
      }
    };
  }, []);

  const currentProject = projects.find((p) => p.id === selection) ?? null;

  const trimmed = query.trim();
  const filtered = trimmed
    ? projects.filter((p) =>
        p.name.toLowerCase().includes(trimmed.toLowerCase()),
      )
    : projects;
  const exactMatches = projects.filter(
    (p) => p.name.toLowerCase() === trimmed.toLowerCase(),
  );
  const selectedName = currentProject?.name;
  const nameCounts = new Map<string, number>();
  for (const project of projects) {
    const name = project.name.toLowerCase();
    nameCounts.set(name, (nameCounts.get(name) ?? 0) + 1);
  }
  const nameIsAmbiguous = (name: string) => (nameCounts.get(name.toLowerCase()) ?? 0) > 1;
  const selectedLabel = selectedName && nameIsAmbiguous(selectedName)
    ? `${selectedName} · ${sharedIds.has(selection ?? "") ? "Across machines" : "This machine"}`
    : selectedName;

  const saving = assign.isPending || createAndAssign.isPending;

  const select = (id: string | null) => {
    setOpen(false);
    setQuery("");
    setSelection(id);
    setNewName(null);
  };

  const onKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      if (!trimmed) return;
      if (exactMatches.length === 1) {
        select(exactMatches[0].id);
      } else if (exactMatches.length === 0) {
        setPendingName(trimmed);
      } else {
        setOpen(true);
      }
    } else if (e.key === "Escape") {
      setOpen(false);
    }
  };

  const confirmCreate = () => {
    if (pendingName == null) return;
    const name = pendingName;
    setPendingName(null);
    setOpen(false);
    setQuery("");
    setNewName(name);
  };

  return (
    <div className="flex flex-wrap items-start gap-3 rounded-xl border border-border bg-card p-4">
      <label
        htmlFor={inputId}
        className="mt-2 text-sm font-semibold text-foreground"
      >
        Project
      </label>

      <div className="relative min-w-56 flex-1">
        <input
          id={inputId}
          type="text"
          role="combobox"
          aria-expanded={open}
          aria-autocomplete="list"
          aria-controls={listId}
          aria-label="Assign to project"
          autoComplete="off"
          placeholder={newName ?? selectedLabel ?? "No project"}
          value={query}
          disabled={saving || projectsQuery.isLoading}
          onChange={(e) => {
            setQuery(e.target.value);
            setOpen(true);
          }}
          onFocus={() => setOpen(true)}
          onBlur={() => {
            // Delay so option mousedown handlers run before the list unmounts.
            if (blurCloseTimerRef.current != null) {
              window.clearTimeout(blurCloseTimerRef.current);
            }
            blurCloseTimerRef.current = window.setTimeout(() => {
              blurCloseTimerRef.current = null;
              setOpen(false);
            }, 120);
          }}
          onKeyDown={onKeyDown}
          className={cn(
            "h-9 w-full rounded-md border border-input bg-card/60 px-3 text-sm shadow-xs transition-colors",
            "placeholder:text-muted-foreground",
            "focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background",
            "disabled:cursor-not-allowed disabled:opacity-50",
          )}
        />

        {open && !!(user && pairedHost) && sharedProjectsQuery.isLoading && (
          <p role="status" className="mt-1 text-xs text-muted-foreground">
            Loading projects across machines…
          </p>
        )}
        {open && !!(user && pairedHost) && sharedProjectsQuery.isError && (
          <p role="status" className="mt-1 text-xs text-muted-foreground">
            Could not load projects across machines.
          </p>
        )}
        {open && (
          <ul
            id={listId}
            role="listbox"
            className="absolute z-20 mt-1 max-h-60 w-full overflow-auto rounded-md border border-border bg-card py-1 text-sm shadow-lg"
          >
            <li role="option" aria-selected={selection == null}>
              <button
                type="button"
                className="block w-full px-3 py-1.5 text-left text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => select(null)}
              >
                No project
              </button>
            </li>
            {filtered.map((p) => (
              <li key={p.id} role="option" aria-selected={p.id === selection}>
                <button
                  type="button"
                  className={cn(
                    "flex w-full items-center gap-2 truncate px-3 py-1.5 text-left text-foreground transition-colors hover:bg-accent",
                    p.id === selection && "bg-accent/60",
                  )}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => select(p.id)}
                >
                  {p.color && <ProjectDot color={p.color} className="size-2" />}
                  <span className="truncate">{p.name}</span>
                  {(sharedIds.has(p.id) || nameIsAmbiguous(p.name)) && (
                    <span className="ml-auto shrink-0 text-xs text-muted-foreground">
                      {sharedIds.has(p.id) ? "Across machines" : "This machine"}
                    </span>
                  )}
                </button>
              </li>
            ))}
            {trimmed && exactMatches.length === 0 && (
              <li role="option" aria-selected={false}>
                <button
                  type="button"
                  className="block w-full truncate px-3 py-1.5 text-left text-foreground transition-colors hover:bg-accent"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => setPendingName(trimmed)}
                >
                  Create “{trimmed}”…
                </button>
              </li>
            )}
          </ul>
        )}
      </div>

      <Button
        type="button"
        disabled={
          saving ||
          projectsQuery.isLoading ||
          (newName == null && selection === projectId)
        }
        onClick={() =>
          newName != null
            ? createAndAssign.mutate(newName)
            : assign.mutate({ next: selection })
        }
      >
        {saving ? "Saving…" : "Save"}
      </Button>
      {onCancel && (
        <Button
          type="button"
          variant="outline"
          disabled={saving}
          onClick={onCancel}
        >
          Cancel
        </Button>
      )}

      {saving && (
        <span className="mt-2 text-xs text-muted-foreground">Saving…</span>
      )}

      {hostLink && (
        <ConfirmProjectHostLink
          link={hostLink}
          saving={assign.isPending}
          onCancel={() => setHostLink(null)}
          onConfirm={() =>
            assign.mutate({
              next: hostLink.project.id,
              approvedVisibility: hostLink.project.visibility ?? "restricted",
            })
          }
        />
      )}
      <Dialog
        open={pendingName != null}
        onOpenChange={(o) => {
          if (!o) setPendingName(null);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Create project?</DialogTitle>
            <DialogDescription>
              No project matches “{pendingName}”. Select it for this session?
              The project is created when you save.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              onClick={() => setPendingName(null)}
            >
              Cancel
            </Button>
            <Button type="button" onClick={confirmCreate}>
              Select new project
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
