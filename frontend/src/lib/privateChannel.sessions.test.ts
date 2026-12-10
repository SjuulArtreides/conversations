import { describe, expect, it } from "vitest";
import {
  checkBody,
  sessionListing,
  type PrivateChannel,
} from "./privateChannel";
const entry = {
  id: "s",
  agent: "codex",
  cwd: "/work",
  title: null,
  messages: 0,
  last_activity: null,
  running: false,
};
const body = (extra: object) => ({
  kind: "sessions",
  sessions: [{ ...entry, ...extra }],
  next: null,
});
describe("private session wire compatibility", () => {
  it.each([
    {},
    { reopenable: true },
    { reopenable: false },
    { resume_mode: "native" },
    { resume_mode: "continuation" },
    { paired_source: { host_id: "host", session_id: "origin" } },
  ])("accepts old and new hosts: %j", (extra) => {
    expect(checkBody(body(extra))).toEqual(body(extra));
  });
  it.each([null, "other", 0])(
    "rejects invalid resume modes: %j",
    (resume_mode) => {
      expect(() => checkBody(body({ resume_mode }))).toThrow();
    },
  );
  it.each([null, "false", 0])(
    "rejects invalid reopenable values: %j",
    (reopenable) => {
      expect(() => checkBody(body({ reopenable }))).toThrow();
    },
  );
});

it.each(["unknown", "working", "background", "needs_input", "ready"])(
  "accepts native readiness %s on the private wire",
  (readiness) => {
    expect(checkBody(body({ readiness }))).toEqual(body({ readiness }));
  },
);
it.each([null, false, 3, "finished", {}, ["ready"]])(
  "rejects malformed native readiness %j",
  (readiness) => {
    expect(() => checkBody(body({ readiness }))).toThrow();
  },
);

it("validates the opted-in origin fields", () => {
  expect(() =>
    checkBody(body({ paired_source: { host_id: "host" } })),
  ).toThrow();
  expect(() =>
    checkBody(body({ paired_source: { host_id: 1, session_id: "s" } })),
  ).toThrow();
});

it("negotiates origin, projects, readiness and terminal fit with old hosts", async () => {
  const calls: unknown[] = [];
  const operation: PrivateChannel["operation"] = async (op, _session, args) => {
    calls.push([op, args]);
    const detail =
      op === "sessions.list.with_origin"
        ? "unknown operation"
        : args?.projects
          ? "malformed operation: unknown field `projects`"
          : args?.readiness
            ? "malformed operation: unknown field `readiness`"
            : args?.terminal_fit
              ? "malformed operation: unknown field `terminal_fit`"
              : null;
    return { status: detail ? "refused" : "executed", detail, body: null };
  };
  const list = sessionListing(operation);
  await list(null, 50, true);
  await list("next", 50, true);
  const args = { after: null, limit: 50, running_only: true };
  const all = { ...args, readiness: true, terminal_fit: true, projects: true };
  const withoutProjects = { ...args, readiness: true, terminal_fit: true };
  expect(calls).toEqual([
    ["sessions.list.with_origin", all],
    ["sessions.list", all],
    ["sessions.list", withoutProjects],
    ["sessions.list", { ...args, terminal_fit: true }],
    ["sessions.list", args],
    ["sessions.list", { ...args, after: "next" }],
  ]);
});

it("requests negotiated origin and does not retry a denial", async () => {
  const calls: string[] = [];
  const denied = sessionListing(async (op) => {
    calls.push(op);
    return { status: "refused", detail: "authority denied", body: null };
  });
  expect((await denied()).status).toBe("refused");
  expect(calls).toEqual(["sessions.list.with_origin"]);
});

it("accepts host-reported terminal sizing metadata and checks its types", () => {
  expect(checkBody(body({ can_write: false, headless: true }))).toEqual(
    body({ can_write: false, headless: true }),
  );
  expect(() => checkBody(body({ can_write: "true" }))).toThrow();
  expect(() => checkBody(body({ headless: null }))).toThrow();
});

it("accepts optional project_id on session entries and rejects non-strings", () => {
  expect(checkBody(body({ project_id: "proj-1" }))).toEqual(
    body({ project_id: "proj-1" }),
  );
  expect(checkBody(body({ project_id: null }))).toEqual(
    body({ project_id: null }),
  );
  expect(() => checkBody(body({ project_id: 123 }))).toThrow();
});
