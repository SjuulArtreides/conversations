import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { usePairedHosts } from "@/lib/hostPairing";
import { LinearDocsCard } from "@/components/LinearDocsCard";
import { readPrivatePrCache } from "@/lib/privatePrCache";
import { Link, Route, Routes, useLocation } from "react-router-dom";
import { renderWithProviders } from "@/test/utils";
import type { Session } from "@/lib/types";
import type {
  ChannelResult,
  PrivateChannel,
  SessionEntry,
} from "@/lib/privateChannel";

vi.mock("@/components/LinearDocsCard", () => ({
  LinearDocsCard: vi.fn(() => null),
}));

vi.mock("@/lib/privatePrCache", () => ({
  readPrivatePrCache: vi.fn().mockResolvedValue({
    prs: [
      {
        url: "https://github.com/acme/private-shell/pull/23",
        owner: "acme",
        repo: "private-shell",
        number: 23,
        status: null,
      },
    ],
    comments: [],
  }),
}));

vi.mock("@/lib/api", () => ({
  api: {
    getSession: vi.fn().mockRejectedValue(new Error("Session not found")),
    setSharing: vi.fn(),
    searchUsers: vi.fn().mockResolvedValue([]),
    userKeyDirectory: vi.fn().mockResolvedValue([]),
  },
}));

const { terminalProps } = vi.hoisted(() => ({
  terminalProps: [] as Record<string, unknown>[],
}));
vi.mock("@/components/LiveTerminal", async () => {
  const { PrivateSessionActionsMenu } =
    await import("@/components/PrivateSessionActionsMenu");
  return {
    LiveTerminal: (props: Record<string, unknown>) => {
      terminalProps.push(props);
      const entry = (props.privateSessions as SessionEntry[] | undefined)?.find(
        (session) => session.id === props.id,
      );
      return (
        <div data-testid="live-terminal">
          {entry && (
            <PrivateSessionActionsMenu
              hostId={props.privateHostId as string}
              session={entry}
            />
          )}
        </div>
      );
    },
  };
});

vi.mock("@/lib/hostControl", async () => {
  const actual =
    await vi.importActual<typeof import("@/lib/hostControl")>(
      "@/lib/hostControl",
    );
  return {
    ...actual,
    unlockAgain: vi.fn(),
    hostControl: {
      ...actual.hostControl,
      privateRead: vi.fn(),
      listAccess: vi.fn(),
      sendReply: vi.fn(),
      reopenSession: vi.fn(),
      addGrant: vi.fn(),
      removeGrant: vi.fn(),
      sharePublication: vi.fn(),
      unsharePublication: vi.fn(),
      publicationStatus: vi.fn(),
      trustPublishedBrowser: vi.fn(),
    },
  };
});

import { api } from "@/lib/api";
import {
  hostControl,
  HostControlError,
  unlockAgain,
  type PublicationAudience,
  type PublicationStatus,
} from "@/lib/hostControl";
import { pairHost } from "@/lib/hostPairing";
import { shareCode } from "@/lib/pairCode";
import { makeTestHost } from "@/lib/testHost";
import { buildSharedLink } from "./SharedSession";
import { PrivateSessionList, PrivateSessionView } from "./PrivateSessions";

const SESSION = "11111111-2222-3333-4444-555555555555";

function message(uuid: string, role: string, blocks: unknown[]) {
  return {
    uuid,
    parent_uuid: null,
    role,
    kind: "mixed",
    model: null,
    is_sidechain: false,
    timestamp: null,
    blocks,
    text: "",
    raw: {},
    usage: null,
  };
}

/** The host's history as the channel serves it: seq is first appearance. */
let sessionRunning = true;
let reopenable: boolean | undefined;
let resumeMode: "native" | "continuation" | undefined;
let listed: SessionEntry[] | undefined;
let rows: { seq: number; message: Record<string, unknown>; sha256: string }[];
function put(m: Record<string, unknown>) {
  const sha256 = btoa(JSON.stringify(m));
  const row = rows.find((r) => r.message.uuid === m.uuid);
  if (row) Object.assign(row, { message: m, sha256 });
  else rows.push({ seq: rows.length + 1, message: m, sha256 });
}

const ok = (body: ChannelResult["body"]): ChannelResult => ({
  status: "executed",
  detail: null,
  body,
});

const channel = {
  historyGet: async (_s: string, after = 0, limit = 32, digest = false) => {
    const page = rows.filter((r) => r.seq > after).slice(0, limit);
    return ok({
      kind: "history",
      items: page.map((r) => ({
        seq: r.seq,
        uuid: r.message.uuid as string,
        size: 1,
        sha256: r.sha256,
        message: digest ? null : r.message,
      })),
      next: null,
    });
  },
  historySearch: async () =>
    ok({
      kind: "search",
      hits: [{ seq: 1, uuid: "u1", snippet: "cargo test matched" }],
    }),
  sessionsList: async () =>
    ok({
      kind: "sessions",
      sessions: listed ?? [
        {
          id: SESSION,
          agent: "claude",
          cwd: "/work/repo",
          title: "Fix the build",
          prs: ["https://github.com/acme/private-shell/pull/23"],
          messages: 2,
          last_activity: null,
          running: sessionRunning,
          reopenable,
          resume_mode: resumeMode,
        },
      ],
      next: null,
    }),
} as unknown as PrivateChannel;

/** One message, served by a second host's channel under the SAME session id. */
const otherHostChannel = {
  historyGet: async () =>
    ok({
      kind: "history",
      items: [
        {
          seq: 1,
          uuid: "other-1",
          size: 1,
          sha256: "o1",
          message: message("other-1", "user", [
            { type: "text", text: "from the other host" },
          ]),
        },
      ],
      next: null,
    }),
} as unknown as PrivateChannel;

/** What the host holds; share/unshare change it, as the real host does. */
let held: PublicationStatus;
const statusOf = (
  state: PublicationStatus["state"],
  audience: PublicationAudience | null,
): PublicationStatus => ({
  state,
  rev: state === "private" ? 0 : 1,
  audience,
  published: 0,
  pending: 0,
  error: null,
});

let HOST: string;
let HOST_KEY: string;
let HOST_DESCRIPTOR: string;

beforeEach(async () => {
  vi.mocked(hostControl.listAccess).mockRejectedValue(
    new HostControlError(
      "Owner grant required to list approved credentials.",
      "refused",
    ),
  );
  sessionRunning = false;
  reopenable = undefined;
  resumeMode = undefined;
  listed = undefined;
  vi.clearAllMocks();
  terminalProps.length = 0;
  localStorage.clear();
  const host = await makeTestHost();
  await pairHost(host.descriptor, "laptop");
  HOST = host.id;
  HOST_KEY = host.key;
  HOST_DESCRIPTOR = host.descriptor;
  rows = [];
  held = statusOf("private", null);
  vi.mocked(hostControl.publicationStatus).mockImplementation(async () => held);
  vi.mocked(hostControl.sharePublication).mockImplementation(
    async (_h, _s, audience) => {
      held = statusOf("syncing", audience);
      return "syncing";
    },
  );
  vi.mocked(hostControl.unsharePublication).mockImplementation(async () => {
    held = statusOf("deletion_pending", null);
    return "deletion_pending";
  });
  vi.mocked(hostControl.privateRead).mockImplementation(((
    hostId: string,
    read: (c: PrivateChannel) => unknown,
  ) =>
    Promise.resolve(
      read(hostId === HOST ? channel : otherHostChannel),
    )) as never);
  vi.mocked(hostControl.sendReply).mockResolvedValue(undefined);
});

afterEach(() => {
  vi.useRealTimers();
});

function SwitchHostLink() {
  const { active } = usePairedHosts();
  return (
    <Link to={`/private/${SESSION}?host=${active}`}>
      Open selected host session
    </Link>
  );
}

const view = () =>
  renderWithProviders(
    <>
      <SwitchHostLink />
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>
    </>,
    { route: `/private/${SESSION}` },
  );

it.each([false, true])("uses effective session write access (%s) for terminal fitting", async (can_write) => {
  listed = [{
    id: SESSION,
    agent: "claude",
    cwd: "/work",
    title: null,
    messages: 1,
    last_activity: null,
    running: true,
    reopenable: true,
    can_write,
  }];
  view();
  await screen.findByTestId("live-terminal");
  expect(terminalProps.at(-1)?.autoFitCanWrite).toBe(can_write);
});

describe("private session list", () => {
  it("lists what the host says this browser may read", async () => {
    renderWithProviders(<PrivateSessionList />);
    expect(await screen.findByText("Fix the build")).toBeInTheDocument();
    expect(screen.getByText("repo")).toBeInTheDocument();
  });

  it("keeps running sessions visible when the archive fails", async () => {
    sessionRunning = true;
    const original = channel.sessionsList;
    const spy = vi
      .spyOn(channel, "sessionsList")
      .mockImplementation((after, limit, running) =>
        running
          ? original(after, limit, running)
          : Promise.reject(new Error("archive failed")),
      );
    try {
      renderWithProviders(<PrivateSessionList />);
      expect(
        await screen.findByRole("link", { name: /Fix the build/ }),
      ).toBeVisible();
      expect(screen.queryByText(/archive failed/)).not.toBeInTheDocument();
    } finally {
      spy.mockRestore();
    }
  });

  it("keeps archived sessions visible when the active refresh fails", async () => {
    const original = channel.sessionsList;
    const spy = vi
      .spyOn(channel, "sessionsList")
      .mockImplementation((after, limit, running) =>
        running
          ? Promise.reject(new Error("active refresh failed"))
          : original(after, limit, running),
      );
    try {
      renderWithProviders(<PrivateSessionList />);
      expect(
        await screen.findByRole("link", { name: /Fix the build/ }),
      ).toBeVisible();
      expect(
        screen.queryByText(/active refresh failed/),
      ).not.toBeInTheDocument();
    } finally {
      spy.mockRestore();
    }
  });

  it.each([
    "unknown, revoked or expired credential or delegation",
    "operation outside the delegation's scope",
  ])(
    "explains access refusal without treating it as a network failure: %s",
    async (detail) => {
      vi.mocked(hostControl.privateRead).mockRejectedValue(
        new HostControlError(detail, "refused"),
      );
      renderWithProviders(<PrivateSessionList />);
      expect(await screen.findByText("Your host refused access")).toBeVisible();
      expect(screen.getByText(/Settings → Host access/)).toHaveTextContent(
        detail,
      );
      expect(
        screen.getByRole("link", { name: "Set up access" }),
      ).toHaveAttribute("href", "/settings");
      expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
      expect(
        screen.queryByText("Your host is not reachable privately"),
      ).not.toBeInTheDocument();
      expect(screen.queryByText("Fix the build")).not.toBeInTheDocument();
      expect(api.setSharing).not.toHaveBeenCalled();
      expect(api.searchUsers).not.toHaveBeenCalled();
    },
  );

  it("says the host is unreachable and shows nothing from anywhere else", async () => {
    vi.mocked(hostControl.privateRead).mockRejectedValue(
      new HostControlError("no route", "transport"),
    );
    renderWithProviders(<PrivateSessionList />);
    expect(
      await screen.findByText("Your host is not reachable privately"),
    ).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Set up access" })).toBeNull();
    expect(screen.getByRole("button", { name: "Retry" })).toBeVisible();
  });

  it("links an unpaired browser to access setup without reading private data", async () => {
    localStorage.clear();
    renderWithProviders(<PrivateSessionList />);
    expect(await screen.findByText("No host is paired")).toBeVisible();
    expect(screen.getByRole("link", { name: "Set up access" })).toHaveAttribute(
      "href",
      "/settings",
    );
    expect(hostControl.privateRead).not.toHaveBeenCalled();
    expect(api.setSharing).not.toHaveBeenCalled();
    expect(api.searchUsers).not.toHaveBeenCalled();
  });
});

it("keeps private sessions unavailable before approval and lets an approved device send a reply", async () => {
  let approved = false;
  vi.mocked(hostControl.privateRead).mockImplementation(((
    _hostId: string,
    read: (c: PrivateChannel) => unknown,
  ) =>
    approved
      ? Promise.resolve(read(channel))
      : Promise.reject(
          new HostControlError("Awaiting laptop approval", "refused"),
        )) as never);
  put(
    message("fixture-message", "user", [
      { type: "text", text: "Private fixture content" },
    ]),
  );
  const { queryClient } = renderWithProviders(
    <Routes>
      <Route path="/private" element={<PrivateSessionList />} />
      <Route path="/private/:id" element={<PrivateSessionView />} />
    </Routes>,
    { route: "/private" },
  );
  expect(await screen.findByText(/Awaiting laptop approval/)).toBeVisible();
  expect(screen.queryByText("Fix the build")).not.toBeInTheDocument();
  approved = true;
  await act(async () => {
    await queryClient.invalidateQueries({ queryKey: ["private", HOST] });
  });
  const session = await screen.findByRole("link", { name: /Fix the build/ });
  await userEvent.click(session);
  const reply = await screen.findByLabelText("Reply");
  await userEvent.type(reply, "hello from phone");
  await userEvent.click(screen.getByRole("button", { name: "Send" }));
  await waitFor(() =>
    expect(hostControl.sendReply).toHaveBeenCalledWith(
      SESSION,
      "hello from phone",
      HOST,
    ),
  );
});

describe("private session view", () => {
  it.each(["refused", "transport"] as const)(
    "offers access setup only for an authorization error in history: %s",
    async (code) => {
      vi.mocked(hostControl.privateRead).mockRejectedValue(
        new HostControlError("history unavailable", code),
      );
      view();
      expect(await screen.findByText(/history unavailable/)).toBeVisible();
      if (code === "refused") {
        expect(
          screen.getByRole("link", { name: "Set up access" }),
        ).toHaveAttribute("href", "/settings");
        expect(
          screen.queryByRole("button", { name: "Retry history" }),
        ).toBeNull();
      } else {
        expect(
          screen.queryByRole("link", { name: "Set up access" }),
        ).toBeNull();
        expect(
          screen.getByRole("button", { name: "Retry history" }),
        ).toBeVisible();
      }
      expect(
        screen.queryByText("Private fixture content"),
      ).not.toBeInTheDocument();
      expect(api.setSharing).not.toHaveBeenCalled();
      expect(api.searchUsers).not.toHaveBeenCalled();
    },
  );

  it("shows host-discovered PR links without querying central PR metadata", async () => {
    view();
    const link = await screen.findByRole("link", {
      name: "acme/private-shell#23",
    });
    expect(link).toHaveAttribute(
      "href",
      "https://github.com/acme/private-shell/pull/23",
    );
  });

  it("renders structured messages and picks up a rewrite of an earlier one", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    put(
      message("u1", "assistant", [
        {
          type: "tool_use",
          id: "toolu_1",
          name: "Bash",
          input: { command: "cargo test" },
        },
      ]),
    );
    put(message("u2", "user", [{ type: "text", text: "anything else?" }]));
    view();
    expect((await screen.findAllByText(/Bash/)).length).toBeGreaterThan(0);
    expect(screen.getByText("anything else?")).toBeInTheDocument();
    // The tool result lands IN message u1 (same seq): a seq-only reader would miss it.
    put(
      message("u1", "assistant", [
        {
          type: "tool_use",
          id: "toolu_1",
          name: "Bash",
          input: { command: "cargo test" },
        },
        { type: "text", text: "all green" },
      ]),
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    expect(await screen.findByText("all green")).toBeInTheDocument();
  });

  it("searches and replies only through the host", async () => {
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Search this session"), "cargo");
    await user.click(screen.getByRole("button", { name: "Search" }));
    expect(await screen.findByText("cargo test matched")).toBeInTheDocument();
    await user.type(screen.getByLabelText("Reply"), "run it again");
    await user.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() =>
      expect(hostControl.sendReply).toHaveBeenCalledWith(
        SESSION,
        "run it again",
        HOST,
      ),
    );
  });

  it("publishes an optional offline read-only copy when enabled and warns that server copies never let anyone type", async () => {
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    // The host, not the server, says what is published now.
    await waitFor(() =>
      expect(hostControl.publicationStatus).toHaveBeenCalledWith(HOST, SESSION),
    );
    // Offline server copy starts collapsed while private.
    const offlineToggle = screen.getByRole("checkbox", {
      name: /offline server copy/i,
    });
    expect(offlineToggle).not.toBeChecked();
    await user.click(offlineToggle);
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Publish" })).toBeEnabled(),
    );
    expect(screen.getByRole("button", { name: "Stop sharing" })).toBeDisabled();
    await user.click(
      screen.getByRole("radio", { name: /entire organization/i }),
    );
    await user.click(screen.getByRole("button", { name: "Publish" }));
    await waitFor(() =>
      expect(hostControl.sharePublication).toHaveBeenCalledWith(HOST, SESSION, {
        visibility: "organization",
      }),
    );
    expect(
      await screen.findByText("Syncing", {
        selector: "[data-publication-state]",
      }),
    ).toBeInTheDocument();
    expect(await screen.findByRole("status")).toHaveTextContent(
      /never let anyone type/i,
    );
    await user.click(
      screen.getByRole("button", { name: "Copy read-only link" }),
    );
    expect(await navigator.clipboard.readText()).toBe(
      `${window.location.origin}/sessions/${SESSION}`,
    );
    // Sharing read-only is not key access, and never the legacy central writer.
    expect(hostControl.addGrant).not.toHaveBeenCalled();
    expect(api.setSharing).not.toHaveBeenCalled();
  });

  it("trusts a colleague's published browser key once via 6-word safety code and copies a private share link", async () => {
    const colleagueKey = {
      kid: "A".repeat(43),
      alg: "es256" as const,
      public_key: "P".repeat(88),
      label: "Chrome on Mac",
      created_at: "2026-12-10T10:00:00Z",
    };
    vi.mocked(api.userKeyDirectory).mockResolvedValue([
      {
        email: "alice@example.com",
        display_name: "Alice",
        keys: [colleagueKey],
      },
    ]);
    vi.mocked(hostControl.listAccess).mockResolvedValue([]);
    vi.mocked(hostControl.trustPublishedBrowser).mockResolvedValue({
      kid: colleagueKey.kid,
    });

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));

    await user.type(screen.getByLabelText("Add teammate"), "alice");
    await user.click(await screen.findByText("alice@example.com"));

    // 6-word safety code matches shareCode(HOST_KEY, public_key) and trust stays disabled until confirmed.
    const expectedCode = await shareCode(HOST_KEY, colleagueKey.public_key);
    expect(
      await screen.findByTestId(`share-code-${colleagueKey.kid}`),
    ).toHaveTextContent(expectedCode);
    const trustButton = screen.getByRole("button", { name: "Verify and share" });
    expect(trustButton).toBeDisabled();

    // Switch initial permission to "Can type".
    await user.click(screen.getByRole("button", { name: "Can type" }));
    await user.click(
      screen.getByRole("checkbox", {
        name: "Confirm safety code for alice@example.com",
      }),
    );
    expect(trustButton).toBeEnabled();
    await user.click(trustButton);

    await waitFor(() =>
      expect(hostControl.trustPublishedBrowser).toHaveBeenCalledWith(HOST, {
        kid: colleagueKey.kid,
        public_key: colleagueKey.public_key,
        label: "alice@example.com",
        kind: "agent",
        compared: true,
        grants: [`history.read:${SESSION}`, `session.write:${SESSION}`],
      }),
    );
    expect(await screen.findByRole("status")).toHaveTextContent(
      /Trusted alice@example\.com/i,
    );

    // Single Copy share link button copies exact /shared/:id#host=... URL.
    await user.click(screen.getByRole("button", { name: "Copy share link" }));
    expect(await navigator.clipboard.readText()).toBe(
      buildSharedLink(window.location.origin, SESSION, HOST_DESCRIPTOR, {
        title: "Fix the build",
      }),
    );
  });

  it("names the passkey and shows the local command when the host cannot approve browsers remotely", async () => {
    const colleagueKey = {
      kid: "A".repeat(43),
      alg: "es256" as const,
      public_key: "P".repeat(88),
      label: "Chrome on Mac",
      created_at: "2026-12-10T10:00:00Z",
    };
    vi.mocked(api.userKeyDirectory).mockResolvedValue([
      { email: "alice@example.com", display_name: "Alice", keys: [colleagueKey] },
    ]);
    vi.mocked(hostControl.listAccess).mockResolvedValue([]);
    vi.mocked(hostControl.trustPublishedBrowser).mockRejectedValue(
      new HostControlError("refused", "refused", {
        label: "Robert's laptop",
        credId: "B".repeat(43),
      }),
    );

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    await user.type(screen.getByLabelText("Add teammate"), "alice");
    await user.click(await screen.findByText("alice@example.com"));
    await screen.findByTestId(`share-code-${colleagueKey.kid}`);
    await user.click(
      screen.getByRole("checkbox", {
        name: "Confirm safety code for alice@example.com",
      }),
    );
    await user.click(screen.getByRole("button", { name: "Verify and share" }));

    expect(
      await screen.findByText(
        "Your passkey 'Robert's laptop' can't approve browsers remotely yet.",
      ),
    ).toBeInTheDocument();
    expect(
      screen.getByText(`conversations passkey allow-remote-approval ${"B".repeat(43)}`),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Open Host access on my laptop" }),
    ).toBeInTheDocument();
  });

  describe("sharing with a browser key that is already trusted", () => {
    const colleagueKey = {
      kid: "A".repeat(43),
      alg: "es256" as const,
      public_key: "P".repeat(88),
      label: "Chrome on Mac",
      created_at: "2026-12-10T10:00:00Z",
    };
    async function shareWith(label: string, hasGrants: boolean) {
      vi.mocked(api.userKeyDirectory).mockResolvedValue([
        { email: "alice@example.com", display_name: "Alice", keys: [colleagueKey] },
      ]);
      vi.mocked(hostControl.listAccess).mockResolvedValue([]);
      vi.mocked(hostControl.addGrant).mockResolvedValue(undefined);
      vi.mocked(hostControl.trustPublishedBrowser).mockRejectedValue(
        new HostControlError("refused", "refused", undefined, {
          label,
          kind: "agent",
          hasGrants,
          canAdd: true,
        }),
      );
      put(message("u1", "user", [{ type: "text", text: "hello" }]));
      view();
      await screen.findByText("hello");
      const user = userEvent.setup();
      await user.click(screen.getByRole("button", { name: "Share…" }));
      await user.type(screen.getByLabelText("Add teammate"), "alice");
      await user.click(await screen.findByText("alice@example.com"));
      await screen.findByTestId(`share-code-${colleagueKey.kid}`);
      await user.click(
        screen.getByRole("checkbox", {
          name: "Confirm safety code for alice@example.com",
        }),
      );
      await user.click(screen.getByRole("button", { name: "Verify and share" }));
      return user;
    }

    it("says the person already has access", async () => {
      await shareWith("alice@example.com", true);
      expect(
        await screen.findByText(
          "alice@example.com already has access to this session (private read).",
        ),
      ).toBeInTheDocument();
    });

    it("gives access to the existing key in one click", async () => {
      const user = await shareWith("alice@example.com", false);
      expect(
        await screen.findByText(
          "alice@example.com's browser is already trusted on your host as 'alice@example.com'.",
        ),
      ).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Give session access" }));
      await waitFor(() =>
        expect(hostControl.addGrant).toHaveBeenCalledWith(
          SESSION,
          colleagueKey.kid,
          ["history.read"],
          HOST,
        ),
      );
    });

    it("does not offer the one-click when the label names someone else", async () => {
      await shareWith("bob@example.com: Chrome", false);
      expect(
        await screen.findByText(
          /alice@example\.com's browser is already trusted on your host as 'bob@example\.com: Chrome'\. That name/,
        ),
      ).toBeInTheDocument();
      expect(
        screen.queryByRole("button", { name: "Give session access" }),
      ).not.toBeInTheDocument();
    });
  });

  it("handles multiple keys, skips revoked/owner keys, keeps dialog open on Escape, and surfaces listAccess errors", async () => {
    const key1 = {
      kid: "1".repeat(43),
      alg: "es256" as const,
      public_key: "A".repeat(88),
      label: "Chrome",
      created_at: "2026-12-10T10:00:00Z",
    };
    const key2 = {
      kid: "2".repeat(43),
      alg: "es256" as const,
      public_key: "B".repeat(88),
      label: "Firefox",
      created_at: "2026-12-09T10:00:00Z",
    };
    const revokedKey = {
      kid: "R".repeat(43),
      alg: "es256" as const,
      public_key: "R".repeat(88),
      label: "Old Safari",
      created_at: "2026-12-08T10:00:00Z",
    };
    const ownerKey = {
      kid: "O".repeat(43),
      alg: "es256" as const,
      public_key: "O".repeat(88),
      label: "Owner Chrome",
      created_at: "2026-12-08T10:00:00Z",
    };
    vi.mocked(hostControl.listAccess).mockResolvedValue([
      {
        kid: revokedKey.kid,
        label: "revoked@example.com",
        alg: "es256",
        kind: "agent",
        revoked: true,
        grants: [],
      },
      {
        kid: ownerKey.kid,
        label: "owner@example.com",
        alg: "es256",
        kind: "owner",
        revoked: false,
        grants: [{ cap: "history.read", session: "*" }],
      },
    ]);
    vi.mocked(api.userKeyDirectory).mockImplementation(async (q) => {
      if (q.includes("multi")) {
        return [
          {
            email: "multi@example.com",
            display_name: "Multi",
            keys: [
              key2,
              key1,
              {
                kid: "X".repeat(43),
                alg: "ed25519" as unknown as "es256",
                public_key: "X".repeat(44),
                label: "Unsupported",
                created_at: "2026-12-11T10:00:00Z",
              },
            ],
          },
        ];
      }
      if (q.includes("revoked")) {
        return [
          {
            email: "revoked@example.com",
            display_name: null,
            keys: [revokedKey],
          },
        ];
      }
      if (q.includes("owner")) {
        return [
          {
            email: "owner@example.com",
            display_name: null,
            keys: [ownerKey],
          },
        ];
      }
      return [];
    });

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));

    // Escape closes the search dropdown without dismissing the Share dialog.
    const search = screen.getByLabelText("Add teammate");
    await user.type(search, "multi");
    expect(
      await screen.findByRole("listbox", { name: "Matching teammates" }),
    ).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(
      screen.queryByRole("listbox", { name: "Matching teammates" }),
    ).toBeNull();
    expect(
      screen.getByRole("dialog", { name: "Share session" }),
    ).toBeInTheDocument();

    // Selecting multi@example.com filters out non-es256, defaults to newest (key1),
    // and switching to key2 updates the safety code and resets confirmation.
    await user.keyboard("{Enter}");
    const code1 = await shareCode(HOST_KEY, key1.public_key);
    const code2 = await shareCode(HOST_KEY, key2.public_key);
    expect(
      await screen.findByTestId(`share-code-${key1.kid}`),
    ).toHaveTextContent(code1);
    const confirm = screen.getByRole("checkbox", {
      name: "Confirm safety code for multi@example.com",
    });
    await user.click(confirm);
    expect(confirm).toBeChecked();
    await user.selectOptions(
      screen.getByLabelText("Choose browser for multi@example.com"),
      key2.kid,
    );
    expect(
      await screen.findByTestId(`share-code-${key2.kid}`),
    ).toHaveTextContent(code2);
    expect(
      screen.getByRole("checkbox", {
        name: "Confirm safety code for multi@example.com",
      }),
    ).not.toBeChecked();

    // Revoked and owner keys are never offered for fresh trust.
    await user.type(search, "revoked@example.com{Enter}");
    expect(
      await screen.findByText(/previously revoked on this host/i),
    ).toBeInTheDocument();
    await user.type(search, "owner@example.com{Enter}");
    expect(
      await screen.findByText(
        /approved owner browser can already read this session/i,
      ),
    ).toBeInTheDocument();
  });

  it("shows trusted owner access before offering a different published browser", async () => {
    const trustedKey = {
      kid: "O".repeat(43),
      alg: "es256" as const,
      public_key: "O".repeat(88),
      label: "Chrome",
      created_at: "2026-12-08T10:00:00Z",
    };
    const newKey = {
      ...trustedKey,
      kid: "N".repeat(43),
      public_key: "N".repeat(88),
      label: "My browser",
      created_at: "2026-12-10T10:00:00Z",
    };
    vi.mocked(hostControl.listAccess).mockResolvedValue([
      {
        kid: trustedKey.kid,
        label: "alice@example.com: Chrome",
        alg: "es256",
        kind: "owner",
        revoked: false,
        grants: [
          { cap: "history.read", session: "*" },
          { cap: "session.write", session: "*" },
        ],
      },
    ]);
    vi.mocked(api.userKeyDirectory).mockResolvedValue([
      { email: "alice@example.com", display_name: "Alice", keys: [newKey] },
    ]);

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    await user.type(screen.getByLabelText("Add teammate"), "alice");
    await user.click(await screen.findByText("alice@example.com"));

    const row = within(await screen.findByTestId("person-alice@example.com"));
    expect(
      row.getByText(/approved owner browser can already read and type/i),
    ).toBeVisible();
    expect(row.queryByText("Confirm who you’re sharing with")).toBeNull();
    expect(row.queryByRole("checkbox")).toBeNull();
    expect(row.queryByRole("button", { name: "Verify and share" })).toBeNull();
    expect(hostControl.addGrant).not.toHaveBeenCalled();
    expect(hostControl.trustPublishedBrowser).not.toHaveBeenCalled();

    await user.click(row.getByText("Manage devices"));
    await user.click(
      row.getByRole("button", {
        name: "Verify a new device for alice@example.com",
      }),
    );
    expect(await row.findByTestId(`share-code-${newKey.kid}`)).toBeVisible();
    expect(row.getByRole("button", { name: "Verify and share" })).toBeDisabled();
  });

  it("refuses to alias an already-trusted key onto another teammate when the directory lies", async () => {
    const malloryKey = {
      kid: "M".repeat(43),
      alg: "es256" as const,
      public_key: "M".repeat(88),
      label: "Chrome",
      created_at: "2026-12-10T10:00:00Z",
    };
    // Host already trusts Mallory's key under Mallory's host-owned label.
    vi.mocked(hostControl.listAccess).mockResolvedValue([
      {
        kid: malloryKey.kid,
        label: "mallory@example.com",
        alg: "es256",
        kind: "agent",
        revoked: false,
        grants: [{ cap: "history.read", session: "other-session" }],
      },
    ]);
    // A compromised directory returns Mallory's kid under Alice's email.
    vi.mocked(api.userKeyDirectory).mockResolvedValue([
      {
        email: "alice@example.com",
        display_name: "Alice",
        keys: [malloryKey],
      },
    ]);

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));

    await user.type(screen.getByLabelText("Add teammate"), "alice");
    await user.click(await screen.findByText("alice@example.com"));

    const aliceRow = await screen.findByTestId("person-alice@example.com");
    expect(within(aliceRow).getByRole("alert")).toHaveTextContent(
      /alice@example\.com's browser is already trusted on your host as 'mallory@example\.com'\. That name doesn't include their email/,
    );
    expect(
      within(aliceRow).queryByRole("button", { name: "Share" }),
    ).toBeNull();
    expect(
      within(aliceRow).queryByRole("button", { name: "Verify and share" }),
    ).toBeNull();
    expect(hostControl.addGrant).not.toHaveBeenCalled();
    expect(hostControl.trustPublishedBrowser).not.toHaveBeenCalled();
  });

  it("shows an explicit error when hostControl.listAccess is refused instead of claiming no one has access", async () => {
    // Default beforeEach mocks listAccess as refused.
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    expect(
      await screen.findByText(/Could not load people with private access/i),
    ).toBeInTheDocument();
    expect(
      screen.queryByText(/No one else has private access/i),
    ).toBeNull();
    expect(screen.getByLabelText("Add teammate")).toBeDisabled();
  });

  it("grants an already-trusted colleague in 1 click without safety codes, and toggles read/write or removes access", async () => {
    vi.mocked(hostControl.addGrant).mockResolvedValue(undefined);
    vi.mocked(hostControl.removeGrant).mockResolvedValue(undefined);
    vi.mocked(hostControl.listAccess).mockResolvedValue([
      {
        kid: "A".repeat(43),
        label: "alice@example.com",
        alg: "es256",
        kind: "agent",
        revoked: false,
        grants: [
          { cap: "history.read", session: SESSION },
          { cap: "session.write", session: SESSION },
        ],
      },
      {
        kid: "B".repeat(43),
        label: "bob@example.com",
        alg: "es256",
        kind: "agent",
        revoked: false,
        grants: [{ cap: "history.read", session: "other-session" }],
      },
      // An owner device is never treated as a colleague even with an email label.
      {
        kid: "O".repeat(43),
        label: "carol@example.com",
        alg: "es256",
        kind: "owner",
        revoked: false,
        grants: [{ cap: "session.write", session: "*" }],
      },
    ]);
    vi.mocked(api.userKeyDirectory).mockResolvedValue([]);

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));

    // Alice already has access to this session and appears automatically.
    const aliceRow = await screen.findByTestId("person-alice@example.com");
    await user.click(
      within(aliceRow).getByRole("button", { name: "Private read" }),
    );
    await waitFor(() =>
      expect(hostControl.removeGrant).toHaveBeenCalledWith(
        SESSION,
        "A".repeat(43),
        ["session.write"],
        HOST,
      ),
    );
    await user.click(
      within(aliceRow).getByRole("button", { name: "Remove alice@example.com" }),
    );
    await waitFor(() =>
      expect(hostControl.removeGrant).toHaveBeenCalledWith(
        SESSION,
        "A".repeat(43),
        ["history.read", "session.write"],
        HOST,
      ),
    );

    // Bob is already trusted from another session: 1-click Allow, zero safety codes.
    const input = screen.getByLabelText("Add teammate");
    await user.type(input, "bob@example.com{Enter}");
    const bobRow = await screen.findByTestId("person-bob@example.com");
    expect(within(bobRow).getByText(/verified on your host/i)).toBeInTheDocument();
    await user.click(within(bobRow).getByRole("button", { name: "Can type" }));
    await user.click(within(bobRow).getByRole("button", { name: "Share" }));
    await waitFor(() =>
      expect(hostControl.addGrant).toHaveBeenCalledWith(
        SESSION,
        "B".repeat(43),
        ["history.read", "session.write"],
        HOST,
      ),
    );
    expect(hostControl.trustPublishedBrowser).not.toHaveBeenCalled();

    // An owner without read access still has an approved browser.
    await user.type(input, "carol@example.com{Enter}");
    const carolRow = await screen.findByTestId("person-carol@example.com");
    expect(
      within(carolRow).getByText(/already trusted as an owner device/i),
    ).toBeInTheDocument();
  });

  it("updates and removes one teammate’s access across their approved browsers", async () => {
    const browser = {
      kid: "A".repeat(43),
      label: "alice@example.com: Desktop",
      alg: "es256",
      kind: "agent",
      revoked: false,
      grants: [{ cap: "history.read", session: SESSION }],
    };
    const phone = {
      ...browser,
      kid: "B".repeat(43),
      label: "alice@example.com: Phone",
    };
    const codingAgent = {
      ...browser,
      kid: "C".repeat(43),
      label: "alice@example.com: Coding agent",
      alg: "ed25519",
    };
    let credentials = [browser, phone, codingAgent];
    vi.mocked(hostControl.listAccess).mockImplementation(async () => credentials);
    vi.mocked(hostControl.addGrant).mockImplementation(async (session, kid, caps) => {
      credentials = credentials.map((cred) =>
        cred.kid === kid
          ? { ...cred, grants: (caps ?? ["session.write"]).map((cap) => ({ cap, session })) }
          : cred,
      );
    });
    vi.mocked(hostControl.removeGrant).mockImplementation(async (session, kid, caps) => {
      credentials = credentials.map((cred) =>
        cred.kid === kid
          ? {
              ...cred,
              grants: cred.grants.filter(
                (grant) => grant.session !== session || !caps?.includes(grant.cap),
              ),
            }
          : cred,
      );
    });

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    const row = within(await screen.findByTestId("person-alice@example.com"));

    expect(row.getAllByText("alice@example.com")).toHaveLength(1);
    const canType = row.getByRole("button", { name: "Can type" });
    await user.click(canType);
    await waitFor(() => expect(canType).toHaveAttribute("aria-pressed", "true"));
    expect(hostControl.addGrant).toHaveBeenCalledTimes(2);
    for (const device of [browser, phone]) {
      expect(hostControl.addGrant).toHaveBeenCalledWith(
        SESSION,
        device.kid,
        ["history.read", "session.write"],
        HOST,
      );
    }

    await user.click(row.getByRole("button", { name: "Remove alice@example.com" }));
    await waitFor(() =>
      expect(screen.queryByTestId("person-alice@example.com")).toBeNull(),
    );
    expect(hostControl.removeGrant).toHaveBeenCalledTimes(2);
    for (const device of [browser, phone]) {
      expect(hostControl.removeGrant).toHaveBeenCalledWith(
        SESSION,
        device.kid,
        ["history.read", "session.write"],
        HOST,
      );
    }
  });

  it("refreshes a colleague who publishes their browser key while the Share dialog is open", async () => {
    let published = false;
    const key = {
      kid: "N".repeat(43),
      alg: "es256" as const,
      public_key: "Q".repeat(88),
      label: "Safari on Mac",
      created_at: "2026-12-11T10:00:00Z",
    };
    vi.mocked(hostControl.listAccess).mockResolvedValue([]);
    vi.mocked(api.userKeyDirectory).mockImplementation(async () =>
      published
        ? [{ email: "dana@example.com", display_name: "Dana", keys: [key] }]
        : [{ email: "dana@example.com", display_name: "Dana", keys: [] }],
    );

    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));

    await user.type(
      screen.getByLabelText("Add teammate"),
      "dana@example.com{Enter}",
    );
    expect(
      await screen.findByText(/has not enabled private sharing/i),
    ).toBeInTheDocument();

    published = true;
    await user.click(screen.getByRole("button", { name: "Refresh" }));
    expect(
      await screen.findByTestId(`share-code-${key.kid}`),
    ).toBeInTheDocument();
  });

  it("stops sharing read-only and shows the deletion as pending until the host confirms it", async () => {
    held = statusOf("shared", { visibility: "organization" });
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    await screen.findByText("Shared", { selector: "[data-publication-state]" });
    await user.click(screen.getByRole("button", { name: "Stop sharing" }));
    await waitFor(() =>
      expect(hostControl.unsharePublication).toHaveBeenCalledWith(
        HOST,
        SESSION,
      ),
    );
    expect(
      await screen.findByText("Deletion pending", {
        selector: "[data-publication-state]",
      }),
    ).toBeInTheDocument();
  });

  it("grants write to an approved key from the same Share dialog", async () => {
    vi.mocked(hostControl.addGrant).mockResolvedValue(undefined);
    vi.mocked(hostControl.removeGrant).mockResolvedValue(undefined);
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Share…" }));
    expect(screen.getByLabelText("Share a session")).toBeInTheDocument();
    expect(
      screen.getByRole("checkbox", { name: "Read this session’s history" }),
    ).toBeChecked();
    await user.click(
      screen.getByRole("checkbox", { name: "Write to this session" }),
    );
    await user.type(
      await screen.findByLabelText("Credential id"),
      "C".repeat(43),
    );
    await user.click(
      screen.getByRole("button", { name: "Allow selected access" }),
    );
    await waitFor(() =>
      expect(hostControl.addGrant).toHaveBeenCalledWith(
        SESSION,
        "C".repeat(43),
        ["history.read", "session.write"],
        HOST,
      ),
    );
    const credential = screen.getByLabelText("Credential id");
    await waitFor(() => expect(credential).toHaveValue(""));
    await user.type(credential, "C".repeat(43));
    await user.click(screen.getByRole("button", { name: "Remove access" }));
    await waitFor(() =>
      expect(hostControl.removeGrant).toHaveBeenCalledWith(
        SESSION,
        "C".repeat(43),
        ["history.read", "session.write"],
        HOST,
      ),
    );
    // The write grant is not publication: nothing reached the server's copy.
    expect(hostControl.sharePublication).not.toHaveBeenCalled();
    expect(api.setSharing).not.toHaveBeenCalled();
  });

  it("binds to one host: the same session id on another paired host is read afresh from it", async () => {
    put(message("u1", "user", [{ type: "text", text: "from the first host" }]));
    view();
    await screen.findByText("from the first host");
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("Reply"), "half typed");
    // Changing the launch host keeps this session open until explicit navigation.
    const other = await makeTestHost();
    await act(async () => {
      await pairHost(other.descriptor, "desktop");
    });
    await userEvent.click(
      screen.getByRole("link", { name: "Open selected host session" }),
    );
    expect(await screen.findByText("from the other host")).toBeInTheDocument();
    expect(screen.queryByText("from the first host")).toBeNull();
    expect(screen.getByLabelText("Reply")).toHaveValue("");
    expect(vi.mocked(hostControl.privateRead).mock.calls.at(-1)?.[0]).toBe(
      other.id,
    );
    await user.type(screen.getByLabelText("Reply"), "to the other host");
    await user.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() =>
      expect(hostControl.sendReply).toHaveBeenCalledWith(
        SESSION,
        "to the other host",
        other.id,
      ),
    );
    await user.click(screen.getByRole("button", { name: "Share…" }));
    await waitFor(() =>
      expect(hostControl.publicationStatus).toHaveBeenCalledWith(
        other.id,
        SESSION,
      ),
    );
    expect(hostControl.publicationStatus).not.toHaveBeenCalledWith(
      HOST,
      SESSION,
    );
  });
});

it.each([true, false])(
  "opens an unpaired private link only if the viewer can read its publication (%s)",
  async (published) => {
    const pairingError = "That host is not paired with this browser.";
    vi.mocked(hostControl.privateRead).mockRejectedValue(
      new HostControlError(pairingError, "not_paired"),
    );
    if (published) {
      vi.mocked(api.getSession).mockResolvedValueOnce({
        publication: { state: "active", rev: 1 },
      } as Session);
    }
    renderWithProviders(
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
        <Route path="/sessions/:id" element={<p>Published session</p>} />
      </Routes>,
      { route: `/private/${SESSION}?host=unpaired&fullscreen=1` },
    );
    expect(
      await screen.findByText(published ? "Published session" : pairingError),
    ).toBeInTheDocument();
    expect(api.getSession).toHaveBeenCalledWith(SESSION);
    expect(screen.queryByTestId("live-terminal")).toBeNull();
  },
);

it("offers an explicit unlock on a locked fullscreen private link", async () => {
  sessionRunning = true;
  vi.mocked(hostControl.privateRead).mockRejectedValue(
    new HostControlError("Device is locked", "locked"),
  );
  vi.mocked(unlockAgain).mockImplementation(async () => {
    vi.mocked(hostControl.privateRead).mockImplementation(((
      _hostId: string,
      read: (c: PrivateChannel) => unknown,
    ) => Promise.resolve(read(channel))) as never);
  });
  renderWithProviders(
    <>
      <SwitchHostLink />
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>
    </>,
    { route: `/private/${SESSION}?fullscreen=1` },
  );
  const button = await screen.findByRole("button", {
    name: "Unlock with passkey",
  });
  expect(unlockAgain).not.toHaveBeenCalled();
  await userEvent.click(button);
  expect(await screen.findByTestId("live-terminal")).toBeVisible();
  expect(unlockAgain).toHaveBeenCalledWith(HOST);
});

describe("private terminal", () => {
  beforeEach(() => {
    sessionRunning = true;
  });
  it("follows a running session's terminal through the live renderer, from this host only", async () => {
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    renderWithProviders(
      <Routes>
        <Route path="/private" element={<PrivateSessionList />} />
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>,
      { route: "/private" },
    );
    const user = userEvent.setup();
    await user.click(await screen.findByText("Fix the build"));
    await userEvent.click(
      await screen.findByRole("button", { name: /Show full conversation/ }),
    );
    await screen.findByText("hello");
    expect(screen.getByTestId("live-terminal")).toBeInTheDocument();
    expect(screen.getByTestId("live-terminal")).toBeInTheDocument();
    expect(terminalProps.at(-1)).toMatchObject({
      id: SESSION,
      agent: "claude",
      privateHostId: HOST,
    });
    // Changing the launch host leaves the current terminal on its original host.
    const other = await makeTestHost();
    await act(async () => {
      await pairHost(other.descriptor, "desktop");
    });
    expect(screen.getByTestId("live-terminal")).toBeInTheDocument();
    expect(terminalProps.every((p) => p.privateHostId === HOST)).toBe(true);
  });

  it("offers the terminal when opened directly, from the host's own list", async () => {
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await userEvent.click(
      await screen.findByRole("button", { name: /Show full conversation/ }),
    );
    await screen.findByText("hello");
    await waitFor(() =>
      expect(screen.getByTestId("live-terminal")).toBeInTheDocument(),
    );
  });

  it("offers no terminal for a session the host does not report running", async () => {
    sessionRunning = false;
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    await screen.findByText("hello");
    await waitFor(() =>
      expect(vi.mocked(hostControl.privateRead)).toHaveBeenCalled(),
    );
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByTestId("live-terminal")).toBeNull();
  });

  it("renders the live terminal above PR metadata so the running agent leads the page", async () => {
    put(message("u1", "user", [{ type: "text", text: "hello" }]));
    view();
    const terminal = await screen.findByTestId("live-terminal");
    const prLink = await screen.findByRole("link", {
      name: "acme/private-shell#23",
    });
    expect(
      terminal.compareDocumentPosition(prLink) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  // Fullscreen first-paint contract for the private view: a `?fullscreen=1`
  // deep link must never flash the normal detail header, PR / Linear cards,
  // or reply composer while the host's session list is still in flight. The
  // shell renders from the first paint, and only when the host reports the
  // session running does the terminal take over.
  it("renders only the fullscreen shell while the host list is deferred", async () => {
    sessionRunning = true;
    // Hold the host's sessions list in flight — this leaves `entry` undefined
    // just like a cold deep link on a page with no cached list yet.
    vi.mocked(hostControl.privateRead).mockImplementation(((
      _hostId: string,
      read: (c: PrivateChannel) => unknown,
    ) => {
      // Treat the sessions-list read differently from every other read by
      // calling it against a stub that never resolves.
      return Promise.race([
        new Promise(() => {}),
        read({
          historyGet: async () => ({
            status: "executed",
            detail: null,
            body: { kind: "history", items: [], next: null },
          }),
          historySearch: async () => ({
            status: "executed",
            detail: null,
            body: { kind: "search", hits: [] },
          }),
          sessionsList: () => new Promise(() => {}),
        } as unknown as PrivateChannel),
      ]);
    }) as never);
    renderWithProviders(
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>,
      { route: `/private/${SESSION}?fullscreen=1` },
    );
    expect(await screen.findByTestId("fullscreen-pending")).toBeInTheDocument();
    // No normal-page content should be visible before the terminal is ready.
    expect(screen.queryByTestId("live-terminal")).toBeNull();
    expect(screen.queryByRole("button", { name: /Rename/ })).toBeNull();
    expect(
      screen.queryByRole("button", { name: /Publish history/ }),
    ).toBeNull();
    expect(screen.queryByLabelText(/Reply/i)).toBeNull();
    expect(
      screen.queryByRole("button", { name: /Show full conversation/ }),
    ).toBeNull();
    expect(
      screen.queryByRole("link", { name: "acme/private-shell#23" }),
    ).toBeNull();
  });
});

describe("new session hand-off", () => {
  function LocationProbe() {
    const location = useLocation();
    return (
      <output data-testid="location">
        {JSON.stringify({ search: location.search, state: location.state })}
      </output>
    );
  }

  it("keeps the new-session fit request when it adds the host to the address", async () => {
    sessionRunning = true;
    renderWithProviders(
      <>
        <LocationProbe />
        <Routes>
          <Route path="/private/:id" element={<PrivateSessionView />} />
        </Routes>
      </>,
      {
        route: {
          pathname: `/private/${SESSION}`,
          state: { fitNewSession: SESSION },
        },
      },
    );
    await waitFor(() =>
      expect(
        JSON.parse(screen.getByTestId("location").textContent ?? "{}"),
      ).toEqual({
        search: `?host=${HOST}`,
        state: { fitNewSession: SESSION },
      }),
    );
  });
});

describe("private session list per host", () => {
  it("keeps each host's list apart in the cache", async () => {
    vi.mocked(hostControl.privateRead).mockImplementation(((
      hostId: string,
      read: (c: PrivateChannel) => unknown,
    ) =>
      hostId === HOST
        ? Promise.resolve(read(channel))
        : Promise.reject(
            new HostControlError("no route", "transport"),
          )) as never);
    renderWithProviders(<PrivateSessionList />);
    expect(await screen.findByText("Fix the build")).toBeInTheDocument();
    const other = await makeTestHost();
    await act(async () => {
      await pairHost(other.descriptor, "desktop");
    });
    // The first host's list is not shown as the second host's.
    expect(
      await screen.findByText("Your host is not reachable privately"),
    ).toBeInTheDocument();
    expect(screen.queryByText("Fix the build")).toBeNull();
  });
});

describe("private card usability", () => {
  it("orders running sessions first and hides only stopped empty sessions", async () => {
    const entry = (
      id: string,
      running: boolean,
      messages: number,
      last_activity: string | null,
    ): SessionEntry => ({
      id,
      agent: "codex",
      cwd: "/Users/me/example",
      title: `${id} task`,
      running,
      messages,
      last_activity,
    });
    listed = [
      entry("Older", false, 2, null),
      entry("Empty", false, 0, null),
      entry("Recent", false, 4, "2026-11-05T10:00:00Z"),
      entry("Running", true, 0, null),
    ];
    renderWithProviders(<PrivateSessionList />);
    await screen.findByText("Running task");
    expect(
      screen
        .getAllByRole("link")
        .filter((a) => !a.closest("details"))
        .map((a) => a.getAttribute("href")),
    ).toEqual([
      "/private/Running?fullscreen=1",
      "/private/Recent",
      "/private/Older",
    ]);
    expect(screen.queryByText("Empty task")).toBeNull();
    await userEvent.click(
      screen.getByText("Stopped sessions without messages (1)"),
    );
    expect(screen.getByText("Empty task")).toBeVisible();
    expect(screen.getByRole("link", { name: /Empty/ })).toHaveAttribute(
      "href",
      "/private/Empty",
    );
  });

  it("renders recent archives in pages while retaining all live sessions", async () => {
    listed = Array.from({ length: 61 }, (_, i) => ({
      id: `archive-${i}`,
      agent: "codex",
      cwd: "/work",
      title: `History ${i}`,
      running: false,
      messages: 1,
      last_activity: null,
    }));
    renderWithProviders(<PrivateSessionList />);
    await screen.findByText("History 0");
    expect(screen.getAllByRole("link")).toHaveLength(24);
    await userEvent.click(
      screen.getByRole("button", { name: /Show more stopped sessions/ }),
    );
    expect(screen.getAllByRole("link")).toHaveLength(48);
  });

  it("offers continuation with imported history using the existing host action", async () => {
    sessionRunning = false;
    resumeMode = "continuation";
    reopenable = true;
    vi.mocked(hostControl.reopenSession).mockResolvedValue({ delivered: true });
    view();
    await userEvent.click(
      await screen.findByRole("button", { name: "Continue locally" }),
    );
    expect(hostControl.reopenSession).toHaveBeenCalledWith(SESSION, HOST);
    expect(
      screen.getByText(/new agent session with the imported history/i),
    ).toBeInTheDocument();
  });

  it.each([undefined, true])(
    "reopens with reopenable=%s and waits for host confirmation",
    async (value) => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
      sessionRunning = false;
      reopenable = value;
      vi.mocked(hostControl.reopenSession).mockResolvedValue({
        delivered: true,
      });
      view();
      await user.click(await screen.findByRole("button", { name: "Reopen" }));
      expect(hostControl.reopenSession).toHaveBeenCalledWith(SESSION, HOST);
      expect(screen.getByRole("button", { name: "Reopening…" })).toBeDisabled();
      expect(screen.queryByTestId("live-terminal")).toBeNull();
      sessionRunning = true;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(5_000);
      });
      await waitFor(() =>
        expect(screen.getByTestId("live-terminal")).toBeInTheDocument(),
      );
      expect(screen.queryByRole("button", { name: "Reopening…" })).toBeNull();
    },
  );

  it("reopens a stopped fullscreen session on the host named in the link", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    const other = await makeTestHost();
    await pairHost(other.descriptor, "other host");
    sessionRunning = false;
    vi.mocked(hostControl.reopenSession).mockImplementation(async (id, host) => {
      if (id !== SESSION || host !== HOST) throw new Error("Unknown session");
      sessionRunning = true;
      return { delivered: true };
    });
    renderWithProviders(
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>,
      { route: `/private/${SESSION}?fullscreen=1&host=${HOST}` },
    );
    await user.click(await screen.findByRole("button", { name: "Reopen" }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5_000);
    });
    expect(await screen.findByTestId("live-terminal")).toBeInTheDocument();
  });

  it("shows reopen errors and allows another attempt", async () => {
    sessionRunning = false;
    vi.mocked(hostControl.reopenSession).mockRejectedValue(
      new Error("Host refused reopen"),
    );
    view();
    await userEvent.click(
      await screen.findByRole("button", { name: "Reopen" }),
    );
    expect(await screen.findByText("Host refused reopen")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Reopen" })).toBeEnabled();
  });

  it("explains missing native data and disables writes for read-only entries", async () => {
    sessionRunning = false;
    reopenable = false;
    view();
    expect(
      await screen.findByRole("button", { name: "Reopen" }),
    ).toBeDisabled();
    expect(
      screen.getByText(/native agent data is unavailable/i),
    ).toBeInTheDocument();
    expect(screen.queryByLabelText("Reply")).toBeNull();
    expect(hostControl.reopenSession).not.toHaveBeenCalled();
  });
});

describe("search private sessions locally", () => {
  it.each(["needle", "ARCHIVE-project", "codex"])(
    "finds matches beyond the first rendered page by %s",
    async (query) => {
      listed = Array.from({ length: 30 }, (_, i) => ({
        id: `item-${i}`,
        agent: "claude",
        cwd: "/work/other",
        title: `History ${i}`,
        running: false,
        messages: 1,
        last_activity: null,
      }));
      listed.push({
        id: "last",
        agent: "codex",
        cwd: "/work/archive-project",
        title: "Find the needle",
        running: false,
        messages: 1,
        last_activity: null,
      });
      renderWithProviders(<PrivateSessionList />);
      const search = await screen.findByRole("searchbox", {
        name: "Search private sessions",
      });
      const reads = vi.mocked(hostControl.privateRead).mock.calls.length;
      await userEvent.type(search, query);
      expect(
        screen.getByRole("link", { name: /Find the needle/ }),
      ).toHaveAttribute("href", "/private/last");
      expect(screen.getAllByRole("link")).toHaveLength(1);
      expect(vi.mocked(hostControl.privateRead).mock.calls.length).toBe(reads);
      await userEvent.clear(search);
      expect(screen.getAllByRole("link")).toHaveLength(24);
      await userEvent.type(search, "no-such-session");
      expect(
        screen.getByText("No matching private sessions."),
      ).toBeInTheDocument();
    },
  );
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}
function historyPage(
  text: string,
  seq: number,
  next: number | null,
): ChannelResult {
  return ok({
    kind: "history",
    items: [
      {
        seq,
        uuid: `page-${seq}`,
        size: 1,
        sha256: `hash-${seq}`,
        message: message(`page-${seq}`, "user", [{ type: "text", text }]),
      },
    ],
    next,
  });
}

describe("progressive private session history", () => {
  it("offers terminal controls before page one and displays page one while page two is delayed", async () => {
    sessionRunning = true;
    const first = deferred<ChannelResult>();
    const second = deferred<ChannelResult>();
    const slow = {
      ...channel,
      historyGet: vi.fn((_id: string, after = 0) =>
        after === 0 ? first.promise : second.promise,
      ),
    };
    vi.mocked(hostControl.privateRead).mockImplementation(((
      _host: string,
      read: (c: PrivateChannel) => unknown,
    ) => Promise.resolve(read(slow))) as never);
    view();
    await screen.findByTestId("live-terminal");
    expect(slow.historyGet).not.toHaveBeenCalled();
    await userEvent.click(
      screen.getByRole("button", { name: /Show full conversation/ }),
    );
    await act(async () =>
      first.resolve(historyPage("First complete page", 1, 1)),
    );
    expect(await screen.findByText("First complete page")).toBeInTheDocument();
    expect(screen.getByText(/Loading more history/)).toBeInTheDocument();
    await act(async () =>
      second.resolve(historyPage("Last complete page", 2, null)),
    );
    expect(await screen.findByText("Last complete page")).toBeInTheDocument();
    expect(screen.getByText("First complete page")).toBeInTheDocument();
    expect(screen.queryByText(/Loading more history/)).toBeNull();
  });

  it("retains complete pages and shows the actual failure if a later page fails", async () => {
    const second = deferred<ChannelResult>();
    const slow = {
      ...channel,
      historyGet: vi.fn(async (_id: string, after = 0) =>
        after === 0 ? historyPage("Retained first page", 1, 1) : second.promise,
      ),
    };
    vi.mocked(hostControl.privateRead).mockImplementation(((
      _host: string,
      read: (c: PrivateChannel) => unknown,
    ) => Promise.resolve(read(slow))) as never);
    view();
    await screen.findByText("Retained first page");
    await act(async () => second.reject(new Error("Page two unavailable")));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Page two unavailable",
    );
    expect(screen.getByText("Retained first page")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Reopen" })).toBeEnabled();
  });

  it("discards a delayed page after switching hosts and does not fetch its next page", async () => {
    const late = deferred<ChannelResult>();
    const get = vi.fn(async (_id: string, after = 0) =>
      after === 0 ? historyPage("Old host first page", 1, 1) : late.promise,
    );
    const slow = { ...channel, historyGet: get };
    vi.mocked(hostControl.privateRead).mockImplementation(((
      host: string,
      read: (c: PrivateChannel) => unknown,
    ) =>
      Promise.resolve(read(host === HOST ? slow : otherHostChannel))) as never);
    view();
    await screen.findByText("Old host first page");
    await waitFor(() => expect(get).toHaveBeenCalledTimes(2));
    const other = await makeTestHost();
    await act(async () => {
      await pairHost(other.descriptor, "desktop");
    });
    await userEvent.click(
      screen.getByRole("link", { name: "Open selected host session" }),
    );
    expect(await screen.findByText("from the other host")).toBeInTheDocument();
    await act(async () => late.resolve(historyPage("Stale late page", 2, 2)));
    expect(screen.queryByText("Old host first page")).toBeNull();
    expect(screen.queryByText("Stale late page")).toBeNull();
    expect(get).toHaveBeenCalledTimes(2);
  });
});

it("cancels pending history on a same-host route change before reading another page", async () => {
  const late = deferred<ChannelResult>();
  const get = vi.fn(async (id: string, after = 0) =>
    id !== SESSION
      ? historyPage("New route history", 1, null)
      : after === 0
        ? historyPage("Old route history", 1, 1)
        : late.promise,
  );
  const slow = { ...channel, historyGet: get };
  vi.mocked(hostControl.privateRead).mockImplementation(((
    _host: string,
    read: (c: PrivateChannel) => unknown,
  ) => Promise.resolve(read(slow))) as never);
  renderWithProviders(
    <>
      <Link to="/private/next">Next session</Link>
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>
    </>,
    { route: `/private/${SESSION}` },
  );
  await screen.findByText("Old route history");
  await userEvent.click(screen.getByRole("link", { name: "Next session" }));
  await screen.findByText("New route history");
  await act(async () => late.resolve(historyPage("Old late history", 2, 2)));
  expect(screen.queryByText("Old route history")).toBeNull();
  expect(screen.queryByText("Old late history")).toBeNull();
  expect(get.mock.calls.filter(([id]) => id === SESSION)).toHaveLength(2);
});

it("opens a fullscreen private terminal with active sessions before history arrives", async () => {
  listed = [
    {
      id: SESSION,
      title: "Current",
      agent: "codex",
      cwd: "/work",
      messages: 1,
      running: true,
      last_activity: null,
    },
    {
      id: "next",
      title: "Next",
      agent: "claude",
      cwd: "/work",
      messages: 1,
      running: true,
      last_activity: null,
    },
  ];
  const delayed = deferred<ChannelResult>();
  const slow = { ...channel, historyGet: () => delayed.promise };
  vi.mocked(hostControl.privateRead).mockImplementation(((
    _host: string,
    read: (c: PrivateChannel) => unknown,
  ) => Promise.resolve(read(slow))) as never);
  renderWithProviders(
    <>
      <SwitchHostLink />
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>
    </>,
    { route: `/private/${SESSION}?fullscreen=1` },
  );
  await screen.findByTestId("live-terminal");
  expect(terminalProps.at(-1)).toMatchObject({
    id: SESSION,
    privateHostId: HOST,
    privateSessions: listed,
  });
  expect(screen.getByRole("link", { name: "← Sessions" })).toHaveAttribute(
    "href",
    "/",
  );
  await userEvent.click(
    screen.getByRole("button", { name: /Show full conversation/ }),
  );
  await act(async () =>
    delayed.resolve(historyPage("Eventually read", 1, null)),
  );
  await screen.findByText("Eventually read");
});

it("does not request history while a cold live session's metadata is pending", async () => {
  sessionRunning = true;
  const metadata = deferred<ChannelResult>();
  const get = vi.fn(async () => historyPage("Lazy body", 1, null));
  const slow = {
    ...channel,
    sessionsList: () => metadata.promise,
    historyGet: get,
  };
  vi.mocked(hostControl.privateRead).mockImplementation(((
    _host: string,
    read: (c: PrivateChannel) => unknown,
  ) => Promise.resolve(read(slow))) as never);
  view();
  expect(screen.queryByTestId("live-terminal")).toBeNull();
  await act(async () => {
    await Promise.resolve();
  });
  expect(get).not.toHaveBeenCalled();
  await act(async () => metadata.resolve(await channel.sessionsList()));
  await screen.findByTestId("live-terminal");
  expect(get).not.toHaveBeenCalled();
  await userEvent.click(
    screen.getByRole("button", { name: /Show full conversation/ }),
  );
  expect(await screen.findByText("Lazy body")).toBeInTheDocument();
  expect(get).toHaveBeenCalledTimes(1);
});

it("polls only active sessions after the archive loads", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  const calls = vi.spyOn(channel, "sessionsList");
  view();
  await screen.findByTestId("private-session");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(16_000);
  });
  expect(calls.mock.calls.filter((call) => !call[2])).toHaveLength(1);
  expect(
    calls.mock.calls.filter((call) => call[2] === true).length,
  ).toBeGreaterThanOrEqual(3);
  calls.mockRestore();
});

it("uses the shared project and activity-sort controls for private cards", async () => {
  listed = [
    {
      id: "older",
      agent: "codex",
      cwd: "/work/one",
      title: "Older task",
      running: false,
      messages: 1,
      last_activity: "2026-11-01T00:00:00Z",
    },
    {
      id: "newer",
      agent: "codex",
      cwd: "/work/two",
      title: "Newer task",
      running: false,
      messages: 1,
      last_activity: "2026-11-05T00:00:00Z",
    },
  ];
  renderWithProviders(<PrivateSessionList />);
  await screen.findByText("Newer task");
  await userEvent.click(screen.getByRole("button", { name: "Sort sessions" }));
  expect(screen.queryByRole("menuitem", { name: /Newest created/ })).toBeNull();
  await userEvent.click(
    screen.getByRole("menuitem", { name: "Least recent activity" }),
  );
  expect(
    screen.getAllByRole("link").map((link) => link.getAttribute("href")),
  ).toEqual(["/private/older", "/private/newer"]);
  await userEvent.click(screen.getByRole("button", { name: "All folders" }));
  await userEvent.click(screen.getByRole("menuitem", { name: /two/ }));
  expect(screen.queryByText("Older task")).toBeNull();
  expect(screen.getByText("Newer task")).toBeVisible();
});

it("opens a live terminal from bounded active metadata while archive loading is pending", async () => {
  sessionRunning = true;
  const original = channel.sessionsList;
  const archive = deferred<ChannelResult>();
  const spy = vi
    .spyOn(channel, "sessionsList")
    .mockImplementation((after, limit, running) =>
      running ? original(after, limit, running) : archive.promise,
    );
  const history = vi.spyOn(channel, "historyGet");
  const rendered = view();
  await screen.findByTestId("live-terminal");
  expect(history).not.toHaveBeenCalled();
  expect(
    screen.getByRole("button", { name: /Show full conversation/ }),
  ).toBeEnabled();
  rendered.unmount();
  spy.mockRestore();
  history.mockRestore();
});

it("ranks a stopped exact title ahead of a running partial match", async () => {
  listed = [
    {
      id: "partial",
      title: "Fix bug later",
      agent: "codex",
      cwd: "/work",
      running: true,
      messages: 2,
      last_activity: "2026-11-05T00:00:00Z",
    },
    {
      id: "exact",
      title: " FIX BUG ",
      agent: "codex",
      cwd: "/work",
      running: false,
      messages: 0,
      last_activity: null,
    },
  ];
  renderWithProviders(<PrivateSessionList />);
  await screen.findByText("Fix bug later");
  await userEvent.type(
    screen.getByRole("searchbox", { name: "Search private sessions" }),
    "fix bug",
  );
  expect(
    screen.getAllByRole("link").map((link) => link.getAttribute("href")),
  ).toEqual(["/private/exact", "/private/partial?fullscreen=1"]);
});

it("clears cached Ready evidence when the active host query fails", async () => {
  const { useHostSessions } = await import("./PrivateSessions");
  listed = [
    {
      id: SESSION,
      agent: "claude",
      cwd: "/work",
      title: "Quiet",
      messages: 1,
      last_activity: null,
      running: true,
      readiness: "ready",
    },
  ];
  function Evidence() {
    const sessions = useHostSessions(HOST);
    const session = sessions.data?.[0];
    return (
      <span>
        {session ? `${session.running}:${session.readiness}` : "loading"}
      </span>
    );
  }
  const { queryClient } = renderWithProviders(<Evidence />);
  expect(await screen.findByText("true:ready")).toBeInTheDocument();
  vi.mocked(hostControl.privateRead).mockRejectedValue(
    new Error("host disconnected"),
  );
  await act(async () => {
    await queryClient.invalidateQueries({
      queryKey: ["private", HOST, "active-sessions"],
    });
  });
  expect(await screen.findByText("true:unknown")).toBeInTheDocument();
});

it("does not mount hidden PR or Linear page cards underneath fullscreen mode", async () => {
  listed = [
    {
      id: SESSION,
      agent: "claude",
      cwd: "/work",
      title: "Running",
      messages: 1,
      last_activity: null,
      running: true,
    },
  ];
  vi.mocked(readPrivatePrCache).mockClear();
  vi.mocked(LinearDocsCard).mockClear();
  const fsView = renderWithProviders(
    <Routes>
      <Route path="/private/:id" element={<PrivateSessionView />} />
    </Routes>,
    { route: `/private/${SESSION}?fullscreen=1&host=${HOST}` },
  );
  await screen.findByTestId("live-terminal");
  expect(
    screen.queryByRole("heading", { name: "Pull requests" }),
  ).not.toBeInTheDocument();
  expect(readPrivatePrCache).not.toHaveBeenCalled();
  expect(LinearDocsCard).not.toHaveBeenCalled();
  fsView.unmount();

  renderWithProviders(
    <Routes>
      <Route path="/private/:id" element={<PrivateSessionView />} />
    </Routes>,
    { route: `/private/${SESSION}?host=${HOST}` },
  );
  expect(
    await screen.findByRole("heading", { name: "Pull requests" }),
  ).toBeInTheDocument();
  await waitFor(() => expect(readPrivatePrCache).toHaveBeenCalled());
  expect(LinearDocsCard).toHaveBeenCalled();
});

it("filters private sessions by Conversations project including No project", async () => {
  const { privateProjects } = await import("@/lib/privateProjects");
  const spy = vi.spyOn(privateProjects, "list").mockResolvedValue([
    {
      id: "proj-a",
      name: "Alpha Workstream",
      description: null,
      color: "blue",
      owner_email: null,
      session_count: 1,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-10T00:00:00Z",
    },
  ]);
  listed = [
    {
      id: "sess-a",
      title: "In Alpha",
      agent: "claude",
      cwd: "/work/one",
      running: false,
      messages: 2,
      last_activity: "2026-12-10T00:00:00Z",
      project_id: "proj-a",
    },
    {
      id: "sess-b",
      title: "Standalone",
      agent: "claude",
      cwd: "/work/one",
      running: false,
      messages: 2,
      last_activity: "2026-12-09T00:00:00Z",
      project_id: null,
    },
  ];
  try {
    renderWithProviders(<PrivateSessionList />);
    await screen.findByText("In Alpha");
    expect(screen.getByText("Standalone")).toBeVisible();
    expect(
      await screen.findByTitle("Project: Alpha Workstream"),
    ).toHaveTextContent("Alpha Workstream");

    const trigger = await screen.findByRole("button", {
      name: "Filter by project",
    });
    await userEvent.click(trigger);
    await userEvent.click(
      screen.getByRole("menuitem", { name: /Alpha Workstream/ }),
    );
    expect(screen.getByText("In Alpha")).toBeVisible();
    expect(screen.queryByText("Standalone")).toBeNull();

    await userEvent.click(
      screen.getByRole("button", { name: "Filter by project" }),
    );
    await userEvent.click(screen.getByRole("menuitem", { name: /No project/ }));
    expect(screen.queryByText("In Alpha")).toBeNull();
    expect(screen.getByText("Standalone")).toBeVisible();
  } finally {
    spy.mockRestore();
  }
});

describe("session project pill", () => {
  const project = {
    id: "proj-a",
    name: "Alpha Workstream",
    description: null,
    color: "blue" as const,
    owner_email: null,
    session_count: 1,
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-10T00:00:00Z",
  };
  const inProject = (): SessionEntry[] => [
    {
      id: SESSION,
      agent: "claude",
      cwd: "/work",
      title: "In Alpha",
      messages: 1,
      last_activity: null,
      running: false,
      project_id: "proj-a",
    },
  ];

  afterEach(() => {
    vi.restoreAllMocks();
    localStorage.removeItem("conversations.shared-hosts");
  });

  it("reads a colleague host's project through the guest list and links to the shared project page", async () => {
    const guest = await makeTestHost();
    localStorage.setItem(
      "conversations.shared-hosts",
      JSON.stringify([
        { id: guest.id, key: guest.key, label: "Colleague", addedAt: 1 },
      ]),
    );
    vi.mocked(hostControl.privateRead).mockImplementation(((
      _hostId: string,
      read: (c: PrivateChannel) => unknown,
    ) => Promise.resolve(read(channel))) as never);
    listed = inProject();
    const { privateProjects } = await import("@/lib/privateProjects");
    const ownerList = vi
      .spyOn(privateProjects, "list")
      .mockRejectedValue(new Error("refused"));
    const sharedList = vi
      .spyOn(privateProjects, "listShared")
      .mockResolvedValue([project]);

    renderWithProviders(
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>,
      { route: `/private/${SESSION}?host=${guest.id}` },
    );

    const pill = await screen.findByTestId("session-project-pill");
    expect(pill).toHaveAttribute(
      "href",
      `/shared/project/proj-a?host=${guest.id}`,
    );
    expect(pill).toHaveTextContent("Alpha Workstream");
    expect(sharedList).toHaveBeenCalledWith(guest.id);
    expect(ownerList).not.toHaveBeenCalled();
  });

  it("keeps the owner list and project page for a paired host", async () => {
    listed = inProject();
    const { privateProjects } = await import("@/lib/privateProjects");
    const ownerList = vi
      .spyOn(privateProjects, "list")
      .mockResolvedValue([project]);
    const sharedList = vi
      .spyOn(privateProjects, "listShared")
      .mockRejectedValue(new Error("must not be called"));

    renderWithProviders(
      <Routes>
        <Route path="/private/:id" element={<PrivateSessionView />} />
      </Routes>,
      { route: `/private/${SESSION}?host=${HOST}` },
    );

    const pill = await screen.findByTestId("session-project-pill");
    expect(pill).toHaveAttribute("href", `/projects/private/${HOST}/proj-a`);
    expect(ownerList).toHaveBeenCalledWith(HOST);
    expect(sharedList).not.toHaveBeenCalled();
  });
});
