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
  expect(() => checkBody(body({ paired_source: { host_id: "host" } }))).toThrow();
  expect(() => checkBody(body({ paired_source: { host_id: 1, session_id: "s" } }))).toThrow();
});

it("negotiates origin and readiness with old hosts", async () => {
  const calls: unknown[] = [];
  const operation: PrivateChannel["operation"] = async (op, _session, args) => {
    calls.push([op, args]);
    if (op === "sessions.list.with_origin") {
      return { status: "refused", detail: "unknown operation", body: null };
    }
    if (args?.readiness) {
      return {
        status: "refused",
        detail: "malformed operation: unknown field `readiness`",
        body: null,
      };
    }
    return { status: "executed", detail: null, body: null };
  };
  const list = sessionListing(operation);
  await list(null, 50, true);
  await list("next", 50, true);
  expect(calls).toEqual([
    ["sessions.list.with_origin", { after: null, limit: 50, running_only: true, readiness: true }],
    ["sessions.list", { after: null, limit: 50, running_only: true, readiness: true }],
    ["sessions.list", { after: null, limit: 50, running_only: true }],
    ["sessions.list", { after: "next", limit: 50, running_only: true }],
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
