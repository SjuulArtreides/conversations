import { expect, test } from "vitest";
import { checkBody } from "./privateChannel";

const credential = {
  approver: "local",
  kid: "a".repeat(43),
  label: "Work browser",
  alg: "es256",
  kind: "owner",
  revoked: false,
  grants: [{ cap: "history.read", session: "*" }],
};

function accessReply(extra: Record<string, unknown> = {}) {
  return { kind: "access", credentials: [{ ...credential, ...extra }] };
}

test("reads approved browser credentials with or without vouch metadata", () => {
  const withVouch = accessReply({
    vouched_by: [{ host_id: "b".repeat(43), label: "Laptop" }],
    vouch_refused: true,
  });
  expect(checkBody(accessReply())).toEqual(accessReply());
  expect(checkBody(withVouch)).toEqual(withVouch);
});

test("rejects malformed or unknown browser vouch metadata", () => {
  for (const extra of [
    { vouched_by: "Laptop" },
    { vouched_by: [{ host_id: 42, label: "Laptop" }] },
    { vouched_by: [{ host_id: "b".repeat(43), label: "Laptop", other: true }] },
    { vouch_refused: "true" },
    { unknown_field: false },
  ]) {
    expect(() => checkBody(accessReply(extra))).toThrow();
  }
});
