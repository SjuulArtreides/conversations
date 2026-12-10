import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import type { Project } from "@/lib/types";
import { Button } from "./ui/button";
import { Chevron } from "./ui/chevron";
import { ProjectDot } from "./ProjectColorPicker";

export const NO_PROJECT_FILTER = "__none__";

interface ConversationsProjectFilterProps {
  projects: Project[];
  counts: Map<string, number>;
  unassignedCount: number;
  value: string;
  onChange: (value: string) => void;
}

export function ConversationsProjectFilter({
  projects,
  counts,
  unassignedCount,
  value,
  onChange,
}: ConversationsProjectFilterProps) {
  const selected =
    value && value !== NO_PROJECT_FILTER
      ? projects.find((project) => project.id === value) ?? null
      : null;
  const label =
    value === NO_PROJECT_FILTER
      ? "No project"
      : selected
        ? selected.name
        : "All projects";

  return (
    <DropdownMenu.Root>
      <DropdownMenu.Trigger asChild>
        <Button
          variant="secondary"
          className="min-w-44 justify-between gap-2"
          aria-label="Filter by project"
        >
          <span className="flex min-w-0 items-center gap-1.5">
            {selected && <ProjectDot color={selected.color} className="size-2" />}
            <span className="truncate" title={label}>
              {label}
            </span>
          </span>
          <Chevron />
        </Button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="end"
          sideOffset={6}
          className="z-50 max-h-80 w-72 overflow-y-auto rounded-lg border border-border bg-card p-1 shadow-xl animate-fade-in"
        >
          <DropdownMenu.Item
            onSelect={() => onChange("")}
            className="flex cursor-pointer items-center justify-between rounded-md px-2.5 py-2 text-sm outline-hidden data-highlighted:bg-accent"
          >
            <span>All projects</span>
            {!value && <span className="text-primary">✓</span>}
          </DropdownMenu.Item>
          <DropdownMenu.Item
            onSelect={() => onChange(NO_PROJECT_FILTER)}
            className="flex cursor-pointer items-center justify-between gap-2 rounded-md px-2.5 py-2 text-sm outline-hidden data-highlighted:bg-accent"
          >
            <span className="text-muted-foreground">No project</span>
            <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
              <span>{unassignedCount}</span>
              {value === NO_PROJECT_FILTER && (
                <span className="text-primary">✓</span>
              )}
            </span>
          </DropdownMenu.Item>
          {projects.length > 0 && (
            <DropdownMenu.Separator className="my-1 h-px bg-border" />
          )}
          {projects.map((project) => (
            <DropdownMenu.Item
              key={project.id}
              onSelect={() => onChange(project.id)}
              className="flex cursor-pointer items-center justify-between gap-2 rounded-md px-2.5 py-2 text-sm outline-hidden data-highlighted:bg-accent"
            >
              <span className="flex min-w-0 items-center gap-2">
                <ProjectDot color={project.color} className="size-2" />
                <span className="truncate" title={project.name}>
                  {project.name}
                </span>
              </span>
              <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                <span>{counts.get(project.id) ?? 0}</span>
                {value === project.id && (
                  <span className="text-primary">✓</span>
                )}
              </span>
            </DropdownMenu.Item>
          ))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}
