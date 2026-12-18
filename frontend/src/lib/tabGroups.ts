import type { ProjectColor } from "./types";

export const TAB_GROUPS_COLLAPSED_KEY = "conversations.tabs.collapsed-groups";
export const UNGROUPED_GROUP_KEY = "__ungrouped__";

export interface TabProjectGroup {
  /** Shared projects use their project ID across linked hosts. */
  key: string;
  hostId: string;
  shared?: boolean;
  projectId: string;
  name: string;
  color: ProjectColor | null;
  href: string;
  hostLabel?: string;
}

export const TODO_GROUP = {
  key: "__todo__",
  name: "TODO",
  color: "slate",
} as const;

export type TabGroup = TabProjectGroup | typeof TODO_GROUP;

export interface TabGroupBucket<T> {
  group: TabGroup | null;
  items: T[];
}

export function readCollapsedTabGroups(): Set<string> {
  try {
    const raw = localStorage.getItem(TAB_GROUPS_COLLAPSED_KEY);
    if (!raw) return new Set();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(parsed.filter((v): v is string => typeof v === "string"));
  } catch {
    return new Set();
  }
}

export function writeCollapsedTabGroups(keys: Set<string>): void {
  try {
    localStorage.setItem(
      TAB_GROUPS_COLLAPSED_KEY,
      JSON.stringify(Array.from(keys)),
    );
  } catch {
    // Ignore storage quota or private-browsing restrictions.
  }
}

/**
 * Partition active tabs into project groups first (sorted deterministically by
 * project name, then host), then TODO, then Ungrouped.
 *
 * With no groups, return a single flat bucket.
 */
export function groupSessionTabs<T>(
  items: T[],
  getGroup: (item: T) => TabGroup | null,
  showEmptyTodo = false,
): { grouped: boolean; buckets: TabGroupBucket<T>[] } {
  const byKey = new Map<string, TabGroupBucket<T>>();
  const ungrouped: T[] = [];
  const todo: T[] = [];

  for (const item of items) {
    const group = getGroup(item);
    if (!group) {
      ungrouped.push(item);
      continue;
    }
    if (group === TODO_GROUP) {
      todo.push(item);
      continue;
    }
    const existing = byKey.get(group.key);
    if (existing) {
      existing.items.push(item);
    } else {
      byKey.set(group.key, { group, items: [item] });
    }
  }

  const showTodo = todo.length > 0 || showEmptyTodo;
  if (byKey.size === 0 && !showTodo) {
    return {
      grouped: false,
      buckets: items.length > 0 ? [{ group: null, items }] : [],
    };
  }

  const projectBuckets = Array.from(byKey.values()).sort((a, b) => {
    const nameOrder = a.group!.name.localeCompare(b.group!.name, undefined, {
      sensitivity: "base",
    });
    if (nameOrder !== 0) return nameOrder;
    return a.group!.key.localeCompare(b.group!.key);
  });

  if (showTodo) projectBuckets.push({ group: TODO_GROUP, items: todo });
  if (ungrouped.length > 0) {
    projectBuckets.push({ group: null, items: ungrouped });
  }

  return { grouped: true, buckets: projectBuckets };
}
