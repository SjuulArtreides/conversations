import type { ProjectColor } from "./types";

export const TAB_GROUPS_COLLAPSED_KEY = "conversations.tabs.collapsed-groups";
export const UNGROUPED_GROUP_KEY = "__ungrouped__";

export interface TabProjectGroup {
  /** Host-scoped stable key: `${hostId}:${projectId}`. */
  key: string;
  hostId: string;
  projectId: string;
  name: string;
  color: ProjectColor | null;
  href: string;
  hostLabel?: string;
}

export interface TabGroupBucket<T> {
  group: TabProjectGroup | null;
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
 * project name, then host) followed by Ungrouped tabs at the end.
 *
 * When no active tab belongs to a project, returns a single flat ungrouped
 * bucket so ungrouped users see the exact same chrome as before.
 */
export function groupSessionTabs<T>(
  items: T[],
  getGroup: (item: T) => TabProjectGroup | null,
): { grouped: boolean; buckets: TabGroupBucket<T>[] } {
  const byKey = new Map<string, TabGroupBucket<T>>();
  const ungrouped: T[] = [];

  for (const item of items) {
    const group = getGroup(item);
    if (!group) {
      ungrouped.push(item);
      continue;
    }
    const existing = byKey.get(group.key);
    if (existing) {
      existing.items.push(item);
    } else {
      byKey.set(group.key, { group, items: [item] });
    }
  }

  if (byKey.size === 0) {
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

  if (ungrouped.length > 0) {
    projectBuckets.push({ group: null, items: ungrouped });
  }

  return { grouped: true, buckets: projectBuckets };
}
