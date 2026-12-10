import { afterEach, describe, expect, it } from "vitest";
import {
  groupSessionTabs,
  readCollapsedTabGroups,
  TAB_GROUPS_COLLAPSED_KEY,
  writeCollapsedTabGroups,
  type TabProjectGroup,
} from "./tabGroups";

function group(
  hostId: string,
  projectId: string,
  name: string,
): TabProjectGroup {
  return {
    key: `${hostId}:${projectId}`,
    hostId,
    projectId,
    name,
    color: "blue",
    href: `/projects/private/${hostId}/${projectId}`,
  };
}

afterEach(() => {
  localStorage.removeItem(TAB_GROUPS_COLLAPSED_KEY);
});

describe("groupSessionTabs", () => {
  it("returns ungrouped flat bucket when no tab belongs to a project", () => {
    const items = [
      { id: "a", group: null },
      { id: "b", group: null },
    ];
    const result = groupSessionTabs(items, (x) => x.group);
    expect(result.grouped).toBe(false);
    expect(result.buckets).toEqual([{ group: null, items }]);
  });

  it("returns empty buckets for an empty list", () => {
    const result = groupSessionTabs([], () => null);
    expect(result.grouped).toBe(false);
    expect(result.buckets).toEqual([]);
  });

  it("places project groups first sorted case-insensitively with host tie-break and Ungrouped last", () => {
    const gZ = group("host-a", "p-z", "zeta");
    const gA2 = group("host-b", "p-1", "Alpha");
    const gA1 = group("host-a", "p-1", "alpha");
    const items = [
      { id: "u1", group: null },
      { id: "z1", group: gZ },
      { id: "a2", group: gA2 },
      { id: "a1", group: gA1 },
      { id: "u2", group: null },
    ];
    const result = groupSessionTabs(items, (x) => x.group);
    expect(result.grouped).toBe(true);
    expect(result.buckets.map((b) => b.group?.key ?? null)).toEqual([
      "host-a:p-1",
      "host-b:p-1",
      "host-a:p-z",
      null,
    ]);
    expect(result.buckets[3].items.map((x) => x.id)).toEqual(["u1", "u2"]);
  });

  it("handles corrupt localStorage gracefully and round-trips collapsed keys", () => {
    localStorage.setItem(TAB_GROUPS_COLLAPSED_KEY, "{not-json");
    expect(Array.from(readCollapsedTabGroups())).toEqual([]);

    writeCollapsedTabGroups(new Set(["host-a:p1", "host-b:p2"]));
    expect(Array.from(readCollapsedTabGroups()).sort()).toEqual([
      "host-a:p1",
      "host-b:p2",
    ]);
  });
});
