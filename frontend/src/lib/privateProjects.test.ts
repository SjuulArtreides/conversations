import { afterEach, expect, it, vi } from "vitest";
import { privateProjects, resetProjectListNegotiation } from "./privateProjects";
import { hostControl } from "./hostControl";
import { checkBody } from "./privateChannel";
vi.mock("./hostControl", () => ({ hostControl: { privateRead: vi.fn() } }));
afterEach(() => {
  vi.resetAllMocks();
  resetProjectListNegotiation();
});
it("fails closed on refused host project mutation and never falls back", async () => {
  const operation = vi
    .fn()
    .mockResolvedValue({
      status: "refused",
      detail: "owner grant required",
      body: null,
    });
  vi.mocked(hostControl.privateRead).mockImplementation(async (_host, read) =>
    read({ operation } as never),
  );
  await expect(privateProjects.assign("host-a", "s", "p")).rejects.toThrow(
    "owner grant required",
  );
  expect(operation).toHaveBeenCalledTimes(1);
});
it("validates project list and membership wire bodies before rendering", () => {
  const project = {
    id: "p",
    name: "One",
    description: null,
    owner_email: null,
    session_count: 2,
    created_at: "now",
    updated_at: "now",
  };
  expect(checkBody({ kind: "projects", projects: [project] })).toEqual({
    kind: "projects",
    projects: [project],
  });
  expect(checkBody({ kind: "project_membership", project_id: null })).toEqual({
    kind: "project_membership",
    project_id: null,
  });
  expect(() =>
    checkBody({
      kind: "projects",
      projects: [{ ...project, session_count: -1 }],
    }),
  ).toThrow();
  expect(() =>
    checkBody({ kind: "project_membership", project_id: 42 }),
  ).toThrow();
  expect(
    checkBody({
      kind: "projects",
      projects: [{ ...project, color: "emerald" }],
    }),
  ).toEqual({
    kind: "projects",
    projects: [{ ...project, color: "emerald" }],
  });
  expect(() =>
    checkBody({
      kind: "projects",
      projects: [{ ...project, color: "neon-purple" }],
    }),
  ).toThrow();
});

it("supports create with color, update, delete, and translates older-host refusals", async () => {
  const project = {
    id: "00000000-0000-4000-8000-000000000001",
    name: "Alpha",
    description: "Desc",
    color: "blue",
    owner_email: null,
    session_count: 0,
    created_at: "2026-12-10T00:00:00Z",
    updated_at: "2026-12-10T00:00:00Z",
  };
  const operation = vi
    .fn()
    .mockResolvedValueOnce({
      status: "executed",
      detail: JSON.stringify(project),
      body: null,
    })
    .mockResolvedValueOnce({
      status: "executed",
      detail: JSON.stringify({ ...project, name: "Beta", color: "amber" }),
      body: null,
    })
    .mockResolvedValueOnce({
      status: "executed",
      detail: JSON.stringify({ deleted: project.id }),
      body: null,
    })
    .mockResolvedValueOnce({
      status: "refused",
      detail: "unknown operation",
      body: null,
    })
    .mockResolvedValueOnce({
      status: "refused",
      detail: "malformed operation: unknown field `color`",
      body: null,
    });
  vi.mocked(hostControl.privateRead).mockImplementation(async (_host, read) =>
    read({ operation } as never),
  );

  const created = await privateProjects.create("host-a", {
    name: "Alpha",
    description: "Desc",
    color: "blue",
  });
  expect(created.color).toBe("blue");
  expect(operation).toHaveBeenNthCalledWith(1, "projects.create", "host", {
    name: "Alpha",
    description: "Desc",
    color: "blue",
  });

  const updated = await privateProjects.update("host-a", project.id, {
    name: "Beta",
    description: "Desc",
    color: "amber",
  });
  expect(updated.name).toBe("Beta");
  expect(updated.color).toBe("amber");
  expect(operation).toHaveBeenNthCalledWith(2, "projects.update", "host", {
    id: project.id,
    name: "Beta",
    description: "Desc",
    color: "amber",
  });

  await privateProjects.delete("host-a", project.id);
  expect(operation).toHaveBeenNthCalledWith(3, "projects.delete", "host", {
    id: project.id,
  });

  await expect(privateProjects.delete("host-a", project.id)).rejects.toThrow(
    "Update Conversations on this host to edit or delete private projects.",
  );
  await expect(
    privateProjects.create("host-a", { name: "Gamma", color: "rose" }),
  ).rejects.toThrow("Update Conversations on this host to set project colors.");
});

it("negotiates projects.list colors flag down to {} on older hosts and remembers it", async () => {
  const project = {
    id: "p1",
    name: "Legacy",
    description: null,
    owner_email: null,
    session_count: 1,
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-10T00:00:00Z",
  };
  const operation = vi
    .fn()
    .mockResolvedValueOnce({
      status: "refused",
      detail: "malformed operation: unknown field `colors`",
      body: null,
    })
    .mockResolvedValue({
      status: "executed",
      detail: null,
      body: { kind: "projects", projects: [project] },
    });
  vi.mocked(hostControl.privateRead).mockImplementation(async (_host, read) =>
    read({ operation } as never),
  );

  expect(await privateProjects.list("host-old")).toEqual([project]);
  expect(await privateProjects.list("host-old")).toEqual([project]);
  expect(operation.mock.calls).toEqual([
    ["projects.list", "host", { colors: true }],
    ["projects.list", "host", {}],
    ["projects.list", "host", {}],
  ]);
});
it("asks again under a new request id when a share claim reply is a journal replay", async () => {
  const claim = { host_key: "K", op: "O", sig: "S" };
  const operation = vi
    .fn()
    .mockResolvedValueOnce({ status: "replayed", detail: null, body: null })
    .mockResolvedValueOnce({
      status: "executed",
      detail: JSON.stringify(claim),
      body: null,
    });
  vi.mocked(hostControl.privateRead).mockImplementation(async (_host, read) =>
    read({ operation } as never),
  );
  await expect(
    privateProjects.shareClaim("host-a", "p", "a@x.com"),
  ).resolves.toEqual(claim);
  expect(operation).toHaveBeenCalledTimes(2);
  expect(operation).toHaveBeenCalledWith("projects.share_claim", "host", {
    project: "p",
    owner: "a@x.com",
  });
});
it("gives up when the host never returns a claim", async () => {
  const operation = vi
    .fn()
    .mockResolvedValue({ status: "replayed", detail: null, body: null });
  vi.mocked(hostControl.privateRead).mockImplementation(async (_host, read) =>
    read({ operation } as never),
  );
  await expect(
    privateProjects.shareClaim("host-a", "p", "a@x.com"),
  ).rejects.toThrow("unreadable claim");
  expect(operation).toHaveBeenCalledTimes(2);
});
