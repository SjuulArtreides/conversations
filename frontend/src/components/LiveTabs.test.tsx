import { TODO_SESSIONS_KEY } from "@/lib/todoSessions";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { onlineManager, QueryClient, useQuery } from "@tanstack/react-query";
import { renderWithProviders } from "@/test/utils";
import {
  filterClosing,
  privateScope,
} from "@/lib/pendingClose";
import { api } from "@/lib/api";
import {
  LIVE_SESSIONS_QUERY_KEY,
  useLiveSessions,
} from "@/lib/useLiveSessions";
import type { LiveSession } from "@/lib/types";
import {
  AllHostSessionTabs,
  LiveTabs,
  PrivateSessionTabs,
  TAB_GROUPS_COLLAPSED_KEY,
  VERTICAL_TABS_COLLAPSED_KEY,
  VERTICAL_TABS_DEFAULT_WIDTH,
  VERTICAL_TABS_MIN_WIDTH,
  VERTICAL_TABS_WIDTH_KEY,
} from "./LiveTabs";
import { privateProjects } from "@/lib/privateProjects";
import { hostControl } from "@/lib/hostControl";

import { useHostSessions } from "@/routes/PrivateSessions";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

const navigate = vi.fn();
vi.mock("react-router-dom", async () => {
  const actual =
    await vi.importActual<typeof import("react-router-dom")>(
      "react-router-dom",
    );
  return { ...actual, useNavigate: () => navigate };
});

function liveSession(overrides: Partial<LiveSession> = {}): LiveSession {
  return {
    id: "sess-1",
    session_id: "sess-1",
    title: "Session one",
    project_path: null,
    started_at: null,
    last_event_at: null,
    mode: "interactive",
    viewer_is_author: true,
    viewer_can_write: true,
    ...overrides,
  };
}

describe("LiveTabs", () => {
  it("renders nothing when the viewer has no live sessions", () => {
    const { container } = renderWithProviders(
      <LiveTabs sessions={[]} currentId="sess-1" />,
    );
    expect(container.querySelector('[role="tablist"]')).toBeNull();
  });

  it("still renders a single tab — the tab is the session's identity", () => {
    // The old behavior hid a lone tab (nothing to switch to). Under the
    // compact session layout the tab IS the session name + activity dot, so
    // it must stay visible even when it's the only one.
    renderWithProviders(
      <LiveTabs
        sessions={[liveSession({ title: "Only live session" })]}
        currentId="sess-1"
      />,
    );
    expect(
      screen.getByRole("tablist", { name: /live sessions/i }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("tab", { name: /only live session/i }),
    ).toHaveAttribute("aria-selected", "true");
  });

  it("renders a tab per session and highlights the current one", () => {
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
      liveSession({ id: "c", title: "Gamma" }),
    ];
    renderWithProviders(<LiveTabs sessions={sessions} currentId="b" />);

    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(3);

    const current = screen.getByRole("tab", { name: /beta/i });
    expect(current).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: /alpha/i })).toHaveAttribute(
      "aria-selected",
      "false",
    );
  });

  it("collapses the live-session list behind a mobile control", async () => {
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
    ];
    const user = userEvent.setup();
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    const toggle = screen.getByRole("button", { name: /show live sessions/i });
    const tablist = screen.getByRole("tablist", { name: /live sessions/i });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(tablist).toHaveClass("hidden");

    await user.click(toggle);

    expect(
      screen.getByRole("button", { name: /hide live sessions/i }),
    ).toHaveAttribute("aria-expanded", "true");
    expect(tablist).not.toHaveClass("hidden");
  });

  it("marks Codex and OpenCode tabs with their source glyph", () => {
    const sessions = [
      liveSession({ id: "a", title: "Alpha", agent: "codex" }),
      liveSession({ id: "b", title: "Beta", agent: "opencode" }),
      liveSession({ id: "c", title: "Gamma", agent: "claude" }),
    ];
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    const codexTab = screen.getByRole("tab", { name: /Alpha/i });
    const opencodeTab = screen.getByRole("tab", { name: /Beta/i });
    const claudeTab = screen.getByRole("tab", { name: /Gamma/i });
    expect(
      within(codexTab).getByLabelText("Codex session"),
    ).toBeInTheDocument();
    expect(
      within(opencodeTab).getByLabelText("OpenCode session"),
    ).toBeInTheDocument();
    expect(
      within(claudeTab).queryByLabelText(/session$/i),
    ).not.toBeInTheDocument();
  });

  it("carries the working directory as the tab tooltip", () => {
    // The compact session layout removed the big session header, so the
    // working directory is only reachable through the tab's native tooltip —
    // regressing this would silently drop that identity cue.
    renderWithProviders(
      <LiveTabs
        sessions={[
          liveSession({
            id: "a",
            title: "Alpha",
            project_path: "/home/dev/my-repo",
          }),
        ]}
        currentId="a"
      />,
    );
    expect(
      screen
        .getByRole("tab", { name: /alpha/i })
        .getAttribute("title")
        ?.split("\n"),
    ).toEqual(expect.arrayContaining(["Alpha", "/home/dev/my-repo"]));
  });

  it("falls back to the cwd basename then a truncated id when no title", () => {
    const sessions = [
      liveSession({ id: "a", title: "", project_path: "/home/dev/my-repo" }),
      liveSession({
        id: "0123456789abcdef",
        title: "",
        project_path: null,
      }),
    ];
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    expect(screen.getByRole("tab", { name: /my-repo/i })).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: /01234567…/ })).toBeInTheDocument();
  });

  it("navigates to a tab's live route on click", async () => {
    navigate.mockClear();
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
    ];
    const user = userEvent.setup();
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    await user.click(screen.getByRole("tab", { name: /beta/i }));
    expect(navigate).toHaveBeenCalledWith("/sessions/b");
  });

  it("does not navigate when clicking the already-current tab", async () => {
    navigate.mockClear();
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
    ];
    const user = userEvent.setup();
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    await user.click(screen.getByRole("tab", { name: /alpha/i }));
    expect(navigate).not.toHaveBeenCalled();
  });

  it("preserves ?fullscreen=1 when switching from a fullscreen URL", async () => {
    navigate.mockClear();
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
    ];
    const user = userEvent.setup();
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />, {
      route: "/sessions/a?fullscreen=1",
    });

    await user.click(screen.getByRole("tab", { name: /beta/i }));
    expect(navigate).toHaveBeenCalledWith("/sessions/b?fullscreen=1");
  });

  it("opens rename through the authored tab context menu", async () => {
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
    ];
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    fireEvent.contextMenu(screen.getByRole("tab", { name: /beta/i }));
    await userEvent.click(
      screen.getByRole("menuitem", { name: /rename session/i }),
    );

    expect(
      screen.getByRole("dialog", { name: /rename session/i }),
    ).toBeInTheDocument();
    expect(screen.getByLabelText("Session title")).toHaveValue("Beta");
  });

  it("opens sharing for the right-clicked session from its popup", async () => {
    vi.spyOn(api, "getLiveSharing").mockResolvedValue([]);
    const user = userEvent.setup();
    renderWithProviders(
      <LiveTabs
        sessions={[
          liveSession({ id: "a", title: "Alpha" }),
          liveSession({ id: "b", title: "Beta" }),
        ]}
        currentId="a"
      />,
    );
    fireEvent.contextMenu(screen.getByRole("tab", { name: /beta/i }));
    await user.click(screen.getByRole("menuitem", { name: /share session/i }));
    expect(
      screen.getByRole("dialog", { name: /^share session$/i }),
    ).toHaveTextContent("Beta");
    await waitFor(() => expect(api.getLiveSharing).toHaveBeenCalledWith("b"));
    expect(
      screen.queryByRole("dialog", { name: /rename session/i }),
    ).not.toBeInTheDocument();
  });

  it("seeds rename with the tab fallback label when no title exists", async () => {
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({
        id: "b",
        title: "",
        project_path: "/home/dev/my-repo",
      }),
    ];
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    fireEvent.contextMenu(screen.getByRole("tab", { name: /my-repo/i }));
    await userEvent.click(
      screen.getByRole("menuitem", { name: /rename session/i }),
    );

    expect(screen.getByLabelText("Session title")).toHaveValue("my-repo");
  });

  it.each([
    ["read-only", false],
    ["write", true],
  ])(
    "keeps the browser context menu for a %s shared tab with nothing to offer",
    (_label, canWrite) => {
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({
          id: "b",
          title: "Beta",
          viewer_is_author: false,
          viewer_can_write: canWrite,
        }),
      ];
      renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

      const allowed = fireEvent.contextMenu(
        screen.getByRole("tab", { name: /beta/i }),
      );

      expect(allowed).toBe(true);
      expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    },
  );

  it("offers owner actions but no grid fit for an authored tab", () => {
    renderWithProviders(
      <LiveTabs
        sessions={[
          liveSession({ id: "a", title: "Alpha" }),
          liveSession({ id: "b", title: "Beta" }),
        ]}
        currentId="a"
      />,
    );
    fireEvent.contextMenu(screen.getByRole("tab", { name: /beta/i }));
    expect(
      screen.getByRole("menuitem", { name: /rename session/i }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("menuitem", { name: /fit columns and rows/i }),
    ).not.toBeInTheDocument();
  });

  it.each(["Rename session", "Share session"])(
    "can reopen the same tab menu after canceling %s",
    async (action) => {
      vi.spyOn(api, "getLiveSharing").mockResolvedValue([]);
      renderWithProviders(
        <LiveTabs
          sessions={[
            liveSession({ id: "a", title: "Alpha" }),
            liveSession({ id: "b", title: "Beta" }),
          ]}
          currentId="a"
        />,
      );
      fireEvent.contextMenu(screen.getByRole("tab", { name: /beta/i }));
      await userEvent.click(screen.getByRole("menuitem", { name: action }));
      await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
      fireEvent.contextMenu(screen.getByRole("tab", { name: /beta/i }));
      expect(
        screen.getByRole("menuitem", { name: action }),
      ).toBeInTheDocument();
    },
  );

  it("labels the first nine tabs with their Ctrl-A index", () => {
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
    ];
    renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

    const alpha = screen.getByRole("tab", { name: /alpha/i });
    expect(alpha.querySelector("kbd")).toHaveTextContent("1");
    const beta = screen.getByRole("tab", { name: /beta/i });
    expect(beta.querySelector("kbd")).toHaveTextContent("2");
  });

  describe("close ✕", () => {
    afterEach(() => vi.restoreAllMocks());

    it("ends the session through the host, then closes it, without a confirm", async () => {
      const end = vi
        .spyOn(hostControl, "endSession")
        .mockResolvedValue(undefined);
      const complete = vi
        .spyOn(api, "completeLive")
        .mockResolvedValue(undefined);
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta" }),
      ];
      const user = userEvent.setup();
      renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

      await user.click(screen.getByRole("button", { name: /end beta/i }));
      await waitFor(() => expect(complete).toHaveBeenCalledWith("b"));
      expect(end).toHaveBeenCalledWith("b");
    });

    it("soft-closes a not-mine session via dismissLive without a confirm", async () => {
      const dismiss = vi
        .spyOn(api, "dismissLive")
        .mockResolvedValue({ session_id: "b" });
      const complete = vi
        .spyOn(api, "completeLive")
        .mockResolvedValue(undefined);
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta", viewer_is_author: false }),
      ];
      const user = userEvent.setup();
      renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

      // The not-mine tab carries a "Close" ✕, not an "End" one.
      expect(
        screen.queryByRole("button", { name: /end beta/i }),
      ).not.toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: /close beta/i }));
      await waitFor(() => expect(dismiss).toHaveBeenCalledWith("b"));
      expect(complete).not.toHaveBeenCalled();
    });

    it("renders a ✕ on every tab (authored ends, not-mine closes)", () => {
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta", viewer_is_author: false }),
      ];
      renderWithProviders(<LiveTabs sessions={sessions} currentId="a" />);

      expect(
        screen.getByRole("button", { name: /end alpha/i }),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: /close beta/i }),
      ).toBeInTheDocument();
    });

    it("drops the clicked tab and hops to the right neighbour before the close response resolves", async () => {
      // Regression: closing used to await the host + complete round-trip
      // before removing the tab or navigating, so a slow host left the ✕'d
      // tab lingering at the top of the page while the user waited.
      navigate.mockClear();
      let completeClose: () => void = () => {};
      vi.spyOn(hostControl, "endSession").mockResolvedValue(undefined);
      vi.spyOn(api, "completeLive").mockImplementation(
        () => new Promise<void>((resolve) => (completeClose = resolve)),
      );
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta" }),
        liveSession({ id: "c", title: "Gamma" }),
      ];
      vi.spyOn(api, "liveSessions").mockResolvedValue(sessions);
      vi.spyOn(api, "liveOrder").mockResolvedValue({
        revision: 0,
        session_ids: sessions.map((s) => s.id),
      });
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false },
          mutations: { retry: false },
        },
      });
      queryClient.setQueryData(LIVE_SESSIONS_QUERY_KEY, sessions);
      function Bar() {
        const { list } = useLiveSessions();
        return <LiveTabs sessions={list} currentId="b" />;
      }
      const user = userEvent.setup();
      renderWithProviders(<Bar />, { queryClient });

      await user.click(screen.getByRole("button", { name: /end beta/i }));

      // Tab goes away before the deferred close resolves.
      await waitFor(() =>
        expect(screen.queryByRole("tab", { name: /beta/i })).toBeNull(),
      );
      expect(screen.getByRole("tab", { name: /alpha/i })).toBeInTheDocument();
      expect(screen.getByRole("tab", { name: /gamma/i })).toBeInTheDocument();
      // Current-tab close hops to the neighbour to the right — before resolve.
      expect(navigate).toHaveBeenCalledWith("/sessions/c");

      act(() => completeClose());
    });

    it("restores the tab when the close call fails", async () => {
      // Regression: a failed close must put the tab back so the user can retry
      // — previously the tab stayed because the invalidation already fired.
      let rejectClose: (reason: Error) => void = () => {};
      vi.spyOn(hostControl, "endSession").mockResolvedValue(undefined);
      vi.spyOn(api, "completeLive").mockImplementation(
        () => new Promise<void>((_, reject) => (rejectClose = reject)),
      );
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta" }),
      ];
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false },
          mutations: { retry: false },
        },
      });
      queryClient.setQueryData(LIVE_SESSIONS_QUERY_KEY, sessions);
      function Bar() {
        const { list } = useLiveSessions();
        return <LiveTabs sessions={list} currentId="a" />;
      }
      const user = userEvent.setup();
      renderWithProviders(<Bar />, { queryClient });

      await user.click(screen.getByRole("button", { name: /end beta/i }));
      await waitFor(() =>
        expect(screen.queryByRole("tab", { name: /beta/i })).toBeNull(),
      );

      await act(async () => {
        rejectClose(new Error("Could not end the session."));
      });

      expect(
        await screen.findByRole("tab", { name: /beta/i }),
      ).toBeInTheDocument();
      expect(
        await screen.findByText(/could not end the session/i),
      ).toBeInTheDocument();
    });

    it("stays closed even when a concurrent live-sessions fetch returns the just-closed id", async () => {
      // Regression: an older poll that was already in flight when the user
      // clicked ✕ used to resolve a moment later and put the closed tab back
      // for a 5-second blip.
      vi.spyOn(hostControl, "endSession").mockResolvedValue(undefined);
      vi.spyOn(api, "completeLive").mockResolvedValue(undefined);
      vi.spyOn(api, "liveOrder").mockResolvedValue({
        revision: 0,
        session_ids: [],
      });
      const sessions = [
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta" }),
      ];
      // The fetch that arrives after close still returns the closed session.
      vi.spyOn(api, "liveSessions").mockResolvedValue(sessions);
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false },
          mutations: { retry: false },
        },
      });
      queryClient.setQueryData(LIVE_SESSIONS_QUERY_KEY, sessions);
      function Bar() {
        const { list } = useLiveSessions();
        return <LiveTabs sessions={list} currentId="a" />;
      }
      const user = userEvent.setup();
      renderWithProviders(<Bar />, { queryClient });

      await user.click(screen.getByRole("button", { name: /end beta/i }));
      await waitFor(() => expect(api.completeLive).toHaveBeenCalledWith("b"));
      // The post-success invalidate refetched api.liveSessions, which still
      // includes "b". The pending-close filter must keep "b" off the bar.
      await waitFor(() => expect(api.liveSessions).toHaveBeenCalled());
      expect(screen.queryByRole("tab", { name: /beta/i })).toBeNull();
    });
  });
});

it("moves a tab with keyboard shortcuts and reports failed saves", async () => {
  const reorder = vi
    .spyOn(api, "reorderLiveSession")
    .mockResolvedValue({ revision: 2, session_ids: ["b", "a"] });
  renderWithProviders(
    <LiveTabs
      sessions={[
        liveSession({ id: "a", title: "Alpha" }),
        liveSession({ id: "b", title: "Beta" }),
      ]}
      currentId="a"
    />,
  );
  fireEvent.keyDown(screen.getByRole("tab", { name: /beta/i }), {
    key: "ArrowLeft",
    altKey: true,
  });
  await waitFor(() => expect(reorder).toHaveBeenCalledWith("b", "a"));
  reorder.mockRejectedValueOnce(new Error("Could not save order"));
  fireEvent.keyDown(screen.getByRole("tab", { name: /alpha/i }), {
    key: "ArrowRight",
    altKey: true,
  });
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Could not save order",
  );
});

it.each(["cancel", "fail", "save"] as const)(
  "previews a wrapped-row drag before release and handles %s",
  async (outcome) => {
    vi.restoreAllMocks();
    let resolve!: (value: { revision: number; session_ids: string[] }) => void;
    let reject!: (error: Error) => void;
    const reorder = vi.spyOn(api, "reorderLiveSession").mockImplementation(
      () =>
        new Promise((yes, no) => {
          resolve = yes;
          reject = no;
        }),
    );
    const sessions = [
      liveSession({ id: "a", title: "Alpha" }),
      liveSession({ id: "b", title: "Beta" }),
      liveSession({ id: "c", title: "Gamma" }),
    ];
    let savedOrder = { revision: 1, session_ids: ["a", "b", "c"] };
    vi.spyOn(api, "liveSessions").mockResolvedValue(sessions);
    vi.spyOn(api, "liveOrder").mockImplementation(async () => savedOrder);
    function Tabs() {
      const { list } = useLiveSessions();
      return <LiveTabs sessions={list} currentId="a" />;
    }
    renderWithProviders(<Tabs />);
    await screen.findByRole("tab", { name: /alpha/i });
    const order = () =>
      screen
        .getAllByRole("tab")
        .map((tab) =>
          ["Alpha", "Beta", "Gamma"].find((title) =>
            tab.textContent?.includes(title),
          ),
        );
    const source = screen.getByRole("tab", { name: /alpha/i }).parentElement!;
    const destination = screen.getByRole("tab", {
      name: /gamma/i,
    }).parentElement!;
    vi.spyOn(destination, "getBoundingClientRect").mockReturnValue({
      left: 0,
      top: 50,
      width: 100,
      height: 30,
    } as DOMRect);
    fireEvent.dragStart(source, { dataTransfer: { setData: vi.fn() } });
    fireEvent(
      destination,
      new MouseEvent("dragover", {
        bubbles: true,
        cancelable: true,
        clientX: 90,
        clientY: 60,
      }),
    );
    expect(order()).toEqual(["Beta", "Gamma", "Alpha"]);
    fireEvent(
      screen.getByRole("tab", { name: /beta/i }).parentElement!,
      new MouseEvent("dragover", {
        bubbles: true,
        cancelable: true,
        clientX: 90,
        clientY: 60,
      }),
    );
    expect(order()).toEqual(["Beta", "Gamma", "Alpha"]);
    expect(reorder).not.toHaveBeenCalled();
    if (outcome === "cancel") {
      fireEvent.dragEnd(source);
      expect(order()).toEqual(["Alpha", "Beta", "Gamma"]);
      expect(reorder).not.toHaveBeenCalled();
      return;
    }
    // Release over either the shifted source or empty space within the strip.
    fireEvent.drop(outcome === "save" ? screen.getByRole("tablist") : source);
    fireEvent.dragEnd(source);
    await waitFor(() => expect(reorder).toHaveBeenCalledWith("a", null));
    expect(order()).toEqual(["Beta", "Gamma", "Alpha"]);
    if (outcome === "fail") {
      reject(new Error("Could not save order"));
      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Could not save order",
      );
      expect(order()).toEqual(["Alpha", "Beta", "Gamma"]);
    } else {
      savedOrder = { revision: 2, session_ids: ["b", "c", "a"] };
      resolve(savedOrder);
      await waitFor(() => expect(source).toHaveAttribute("draggable", "true"));
      expect(order()).toEqual(["Beta", "Gamma", "Alpha"]);
    }
  },
);

it.each([
  ["b", "a", 10, "a"],
  ["a", "b", 90, null],
  ["a", "b", 10, "b"],
])(
  "drags %s onto %s at %s and saves the insertion point",
  async (id, target, clientX, beforeId) => {
    vi.restoreAllMocks();
    const reorder = vi
      .spyOn(api, "reorderLiveSession")
      .mockResolvedValue({ revision: 2, session_ids: ["b", "a"] });
    renderWithProviders(
      <LiveTabs
        sessions={[
          liveSession({ id: "a", title: "Alpha" }),
          liveSession({ id: "b", title: "Beta" }),
        ]}
        currentId="a"
      />,
    );
    expect(
      screen.queryByRole("button", { name: /move .* (left|right)/i }),
    ).not.toBeInTheDocument();
    const tabs = screen.getAllByRole("tab");
    const source = tabs[id === "a" ? 0 : 1].parentElement!;
    const destination = tabs[target === "a" ? 0 : 1].parentElement!;
    vi.spyOn(destination, "getBoundingClientRect").mockReturnValue({
      left: 0,
      width: 100,
    } as DOMRect);
    fireEvent.dragStart(source, { dataTransfer: { setData: vi.fn() } });
    fireEvent(
      destination,
      new MouseEvent("drop", { bubbles: true, cancelable: true, clientX }),
    );
    await waitFor(() => expect(reorder).toHaveBeenCalledWith(id, beforeId));
  },
);

it.each([
  ["recent screen change", true, 14_999, "Status unknown"],
  ["idle screen", true, 15_000, "Status unknown"],
  ["no screen data", true, null, "Status unknown"],
  ["disconnected", false, 0, "Disconnected"],
] as const)(
  "keeps legacy %s independent of completion",
  (_name, attached, age, label) => {
    const now = Date.now();
    const clock = vi.spyOn(Date, "now").mockReturnValue(now);
    try {
      renderWithProviders(
        <LiveTabs
          sessions={[
            liveSession({
              id: "a",
              cli_attached: attached,
              last_pty_at:
                age === null ? null : new Date(now - age).toISOString(),
            }),
            liveSession({ id: "b", cli_attached: false }),
          ]}
          currentId="a"
        />,
      );
      expect(
        within(screen.getAllByRole("tab")[0]).getByTitle(label),
      ).toBeInTheDocument();
    } finally {
      clock.mockRestore();
    }
  },
);

describe("private active-session tabs", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("uses the same tabs and keyboard navigation but keeps private routes and fullscreen", async () => {
    const { PrivateSessionTabs } = await import("./LiveTabs");
    const sessions = ["one", "two"].map((id) => ({
      id,
      title: `Private ${id}`,
      agent: "codex",
      cwd: "/work",
      messages: 2,
      running: true,
      last_activity: null,
    }));
    const reorder = vi.spyOn(api, "reorderLiveSession").mockClear();
    renderWithProviders(
      <PrivateSessionTabs sessions={sessions} hostId="host" currentId="one" />,
      { route: "/private/one?fullscreen=1" },
    );
    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(2);
    expect(tabs[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(tabs[0], { key: "ArrowRight" });
    expect(tabs[1]).toHaveFocus();
    await userEvent.click(tabs[1]);
    expect(navigate).toHaveBeenLastCalledWith("/private/two?fullscreen=1");
    fireEvent.keyDown(tabs[1], { key: "ArrowLeft", altKey: true });
    await waitFor(() =>
      expect(screen.getAllByRole("tab")[0]).toHaveTextContent("Private two"),
    );
    expect(reorder).not.toHaveBeenCalled();
    expect(
      screen.getAllByRole("button", { name: /^End Private/ }),
    ).toHaveLength(2);
    const end = vi.spyOn(hostControl, "endSession").mockResolvedValue();
    fireEvent.contextMenu(screen.getAllByRole("tab")[0], {
      clientX: 30,
      clientY: 40,
    });
    expect(
      screen.getByRole("menuitem", { name: "Restart session" }),
    ).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await userEvent.click(
      screen.getByRole("button", { name: "End Private one" }),
    );
    await waitFor(() => expect(end).toHaveBeenCalledWith("one", "host"));
    // The same Ctrl-A shortcut uses the private route and the displayed order.
    fireEvent.keyDown(document, { key: "a", ctrlKey: true });
    fireEvent.keyDown(document, { key: "1" });
    expect(navigate).toHaveBeenLastCalledWith("/private/two?fullscreen=1");
  });

  it.each([
    ["working", "Working"],
    ["background", "Background work"],
    ["needs_input", "Needs you"],
    ["ready", "Ready"],
    ["unknown", "Status unknown"],
    [undefined, "Status unknown"],
  ] as const)(
    "shows native %s even when the transcript is quiet",
    async (readiness, label) => {
      const { PrivateSessionTabs } = await import("./LiveTabs");
      const session = {
        id: "quiet",
        title: "Quiet private",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: "2020-01-01T00:00:00Z",
        readiness,
      };
      renderWithProviders(
        <PrivateSessionTabs
          sessions={[session]}
          hostId="host"
          currentId="quiet"
        />,
      );
      expect(
        within(screen.getByRole("tab")).getByRole("img", { name: label }),
      ).toBeInTheDocument();
    },
  );

  it("removes a private tab immediately and restores it when the host end fails", async () => {
    const { PrivateSessionTabs } = await import("./LiveTabs");
    navigate.mockClear();
    let settle: {
      resolve: () => void;
      reject: (err: Error) => void;
    } = { resolve: () => {}, reject: () => {} };
    vi.spyOn(hostControl, "endSession").mockImplementation(
      () =>
        new Promise<void>((resolve, reject) => {
          settle = { resolve, reject };
        }),
    );
    const sessions = [
      {
        id: "one",
        title: "Private one",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
      {
        id: "two",
        title: "Private two",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
    ];
    const queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    queryClient.setQueryData(["private", "host", "sessions"], sessions);
    queryClient.setQueryData(["private", "host", "active-sessions"], sessions);
    function Bar() {
      // Mirror useHostSessions by pulling from the active-sessions cache —
      // the real parent re-renders from this exact key.
      const { data = [] } = useQuery<typeof sessions>({
        queryKey: ["private", "host", "active-sessions"],
        queryFn: () => Promise.resolve(sessions),
        staleTime: Infinity,
      });
      return (
        <PrivateSessionTabs sessions={data} hostId="host" currentId="one" />
      );
    }
    const user = userEvent.setup();
    renderWithProviders(<Bar />, { route: "/private/one", queryClient });

    await user.click(screen.getByRole("button", { name: "End Private one" }));
    // The tab for "one" goes away now; navigate hops to the neighbour.
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: /private one/i })).toBeNull(),
    );
    expect(navigate).toHaveBeenCalledWith("/private/two");

    await act(async () => {
      settle.reject(new Error("host rejected the end"));
    });

    // A failed end restores the tab so the user can retry.
    expect(
      await screen.findByRole("tab", { name: /private one/i }),
    ).toBeInTheDocument();
  });

  it("keeps a private tab closed when an invalidate refetch still returns it as running", async () => {
    const confirmation = deferred<"terminal_exited">();
    const { PrivateSessionTabs } = await import("./LiveTabs");
    const sessions = [
      {
        id: "one",
        title: "Private one",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
      {
        id: "two",
        title: "Private two",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
    ];
    vi.spyOn(hostControl, "endSession").mockReturnValue(confirmation.promise);
    const queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    queryClient.setQueryData(["private", "host", "sessions"], sessions);
    queryClient.setQueryData(["private", "host", "active-sessions"], sessions);
    function Bar() {
      // Mirror useHostSessions: the real queryFn drops closing ids via
      // filterClosing, so a refetch that still carries the just-closed id
      // (because the host hasn't finished reaping the agent yet) is filtered
      // here before it reaches the tab bar.
      const { data = [] } = useQuery<typeof sessions>({
        queryKey: ["private", "host", "active-sessions"],
        queryFn: () => Promise.resolve(filterClosing(privateScope("host"), sessions)),
        staleTime: 0,
      });
      return (
        <PrivateSessionTabs sessions={data} hostId="host" currentId="one" />
      );
    }
    const user = userEvent.setup();
    renderWithProviders(<Bar />, { route: "/private/one", queryClient });

    await user.click(screen.getByRole("button", { name: "End Private one" }));
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: /private one/i })).toBeNull(),
    );
    // A running snapshot can arrive while End is waiting for exit proof.
    await act(async () => {
      await queryClient.refetchQueries({
        queryKey: ["private", "host", "active-sessions"],
      });
    });
    expect(
      screen.queryByRole("tab", { name: /private one/i }),
    ).toBeNull();
    await act(async () => confirmation.resolve("terminal_exited"));
  });

  it("drops the tab immediately when ending from the Actions menu, not only from the ✕", async () => {
    // Regression: the context-menu "End session" used to await the signed end
    // and the follow-up refresh before updating the tab bar, so the tab
    // lingered for the whole host round-trip.
    const { PrivateSessionTabs } = await import("./LiveTabs");
    vi.spyOn(hostControl, "privateRead").mockResolvedValue([]);
    let settle: () => void = () => {};
    vi.spyOn(hostControl, "endSession").mockImplementation(
      () => new Promise<void>((resolve) => (settle = resolve)),
    );
    const sessions = [
      {
        id: "one",
        title: "Private one",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
      {
        id: "two",
        title: "Private two",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
    ];
    const queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false },
        mutations: { retry: false },
      },
    });
    queryClient.setQueryData(["private", "host", "sessions"], sessions);
    queryClient.setQueryData(["private", "host", "active-sessions"], sessions);
    function Bar() {
      const { data = [] } = useQuery<typeof sessions>({
        queryKey: ["private", "host", "active-sessions"],
        queryFn: () => Promise.resolve(sessions),
        staleTime: Infinity,
      });
      return (
        <PrivateSessionTabs sessions={data} hostId="host" currentId="one" />
      );
    }
    const user = userEvent.setup();
    renderWithProviders(<Bar />, { route: "/private/one", queryClient });

    fireEvent.contextMenu(screen.getByRole("tab", { name: /private one/i }), {
      clientX: 10,
      clientY: 10,
    });
    await user.click(screen.getByRole("menuitem", { name: "End session" }));

    // The tab goes away before the host answers the signed end.
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: /private one/i })).toBeNull(),
    );
    expect(hostControl.endSession).toHaveBeenCalledWith("one", "host");
    settle();
  });

  it("marks a private tab with an accessible lock icon, not an emoji", async () => {
    const { PrivateSessionTabs } = await import("./LiveTabs");
    const sessions = [
      {
        id: "one",
        title: "Private one",
        agent: "codex",
        cwd: "/work",
        messages: 2,
        running: true,
        last_activity: null,
      },
    ];
    renderWithProviders(
      <PrivateSessionTabs sessions={sessions} hostId="host" currentId="one" />,
    );
    const tab = screen.getByRole("tab", { name: /private one/i });
    // Accessible label survives, but the glyph is a real SVG icon — no emoji.
    const marker = within(tab).getByLabelText("Private session");
    expect(marker.tagName.toLowerCase()).toBe("svg");
    expect(marker.textContent ?? "").not.toMatch(/🔒/);
  });
});

it("shows both hosts with colliding session IDs and keeps navigation and ending on the right host", async () => {
  const { PrivateSessionTabs } = await import("./LiveTabs");
  const { activeHost } = await import("@/lib/hostPairing");
  const session = {
    id: "same",
    title: "Laptop task",
    agent: "codex",
    cwd: "/work",
    messages: 2,
    running: true,
    last_activity: null,
  };
  const end = vi.spyOn(hostControl, "endSession").mockResolvedValue();
  const selected = activeHost();
  renderWithProviders(
    <PrivateSessionTabs
      sessions={[session]}
      hostId="laptop"
      hostLabel="Laptop"
      currentId="same"
      otherHosts={[
        {
          hostId: "desktop",
          label: "Desktop",
          sessions: [{ ...session, title: "Desktop task" }],
        },
      ]}
    />,
    { route: "/private/same?fullscreen=1&host=laptop" },
  );
  const tabs = screen.getAllByRole("tab");
  expect(tabs).toHaveLength(2);
  const desktopTab = screen.getByRole("tab", { name: /Desktop task/ });
  expect(screen.getByRole("tab", { name: /Laptop task/ })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  expect(desktopTab).toHaveAttribute("aria-selected", "false");
  expect(within(desktopTab).getByLabelText("Host: Desktop")).toBeVisible();
  await userEvent.click(desktopTab);
  expect(navigate).toHaveBeenLastCalledWith(
    "/private/same?fullscreen=1&host=desktop",
  );
  expect(activeHost()).toEqual(selected);
  await userEvent.click(
    screen.getByRole("button", { name: "End Desktop task" }),
  );
  await waitFor(() => expect(end).toHaveBeenCalledWith("same", "desktop"));
});

it("collects running sessions from other paired hosts even when one host is offline", async () => {
  const { AllHostSessionTabs } = await import("./LiveTabs");
  localStorage.setItem(
    "conversations.hosts",
    JSON.stringify({
      active: "a".repeat(43),
      hosts: [
        { id: "a".repeat(43), label: "Laptop" },
        { id: "b".repeat(43), label: "Desktop" },
        { id: "c".repeat(43), label: "Offline" },
      ],
    }),
  );
  const session = {
    id: "one",
    title: "Local task",
    agent: "codex",
    cwd: "/work",
    messages: 2,
    running: true,
    last_activity: null,
  };
  const read = vi
    .spyOn(hostControl, "privateRead")
    .mockImplementation(async (hostId) => {
      if (hostId === "c".repeat(43)) throw new Error("Offline");
      if (hostId === "a".repeat(43)) return [] as never;
      return [{ ...session, title: "Remote task" }] as never;
    });
  renderWithProviders(
    <AllHostSessionTabs
      sessions={[session]}
      hostId={"a".repeat(43)}
      currentId="one"
    />,
  );
  expect(await screen.findByRole("tab", { name: /Remote task/ })).toBeVisible();
  expect(screen.getByRole("tab", { name: /Local task/ })).toBeVisible();
  expect(read).toHaveBeenCalledWith("b".repeat(43), expect.any(Function), {
    allowUnlock: false,
  });
  expect(read).toHaveBeenCalledWith("c".repeat(43), expect.any(Function), {
    allowUnlock: false,
  });
});

describe("all-hosts close", () => {
  const active = ["private", "host", "active-sessions"];
  const archive = ["private", "host", "sessions"];
  const rows = ["Alpha", "Beta"].map((id) => ({
    id: id.toLowerCase(),
    title: id + " task",
    agent: "codex",
    cwd: "/work",
    messages: 1,
    running: true,
    last_activity: null,
  }));

  function mount(archiveOnly = false) {
    localStorage.clear();
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    client.setQueryData(archive, rows);
    if (!archiveOnly) client.setQueryData(active, rows);
    function Bar() {
      const sessions = useHostSessions("host");
      return (
        <AllHostSessionTabs
          sessions={sessions.data ?? []}
          hostId="host"
          currentId="beta"
        />
      );
    }
    renderWithProviders(<Bar />, { queryClient: client });
    return client;
  }
  const close = (id: string) =>
    fireEvent.click(
      screen.getByRole("button", { name: "End " + id + " task" }),
    );
  const tab = (id: string) =>
    screen.queryByRole("tab", { name: new RegExp(id) });
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    onlineManager.setOnline(true);
  });

  it("hides an archive-only tab before delivery and restores it on a queue error", async () => {
    const end = deferred<void>();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    vi.spyOn(hostControl, "privateRead").mockReturnValue(new Promise(() => {}));
    const client = mount(true);
    expect(client.getQueryData(active)).toBeUndefined();
    close("Alpha");
    expect(tab("Alpha")).toBeNull();
    await act(async () =>
      end.reject(new Error("terminal control queue unavailable")),
    );
    expect(tab("Alpha")).toBeVisible();
    expect(
      screen.getByText(/terminal control queue unavailable/),
    ).toBeVisible();
  });

  it("keeps a queued stop hidden across polling and reconnect and reports a still-running session at the deadline", async () => {
    vi.useFakeTimers();
    const end = deferred<void>();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    const read = vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    mount();
    close("Alpha");
    await act(async () => vi.advanceTimersByTimeAsync(5000));
    expect(tab("Alpha")).toBeNull();
    const before = read.mock.calls.length;
    await act(async () => {
      onlineManager.setOnline(false);
      onlineManager.setOnline(true);
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(read.mock.calls.length).toBeGreaterThan(before);
    expect(tab("Alpha")).toBeNull();
    await act(async () => vi.advanceTimersByTimeAsync(40_010));
    expect(tab("Alpha")).toBeVisible();
    expect(screen.getByText(/stop could not be confirmed/i)).toBeVisible();
  });

  it("restores the tab on timeout and ignores a late delivery answer", async () => {
    vi.useFakeTimers();
    const end = deferred<void>();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    mount();
    close("Alpha");
    await act(async () => vi.advanceTimersByTimeAsync(45_010));
    expect(tab("Alpha")).toBeVisible();
    await act(async () => end.resolve());
    expect(screen.getAllByText(/stop could not be confirmed/i)).toHaveLength(1);
    expect(tab("Alpha")).toBeVisible();
  });

  it("warns on the next app load when the page closed during delivery", async () => {
    const { default: App } = await import("@/App");
    const end = deferred<void>();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    mount();
    close("Alpha");
    window.dispatchEvent(new Event("pagehide"));
    cleanup();
    renderWithProviders(<App />, {route: "/login"});
    expect(screen.getByText(/page closed before a session stop could be confirmed/i)).toBeVisible();
    await act(async () => end.reject(new Error("page closed")));
  });

  it("restores a disconnected wrapper's tab and retains the warning across polls", async () => {
    vi.useFakeTimers();
    const end = deferred<void>();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    const read = vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    mount();
    close("Alpha");
    read.mockResolvedValue([rows[1]]);
    await act(async () => vi.advanceTimersByTimeAsync(5_000));
    expect(tab("Alpha")).toBeNull();
    await act(async () => end.reject(new Error("The host lost the wrapper connection.")));
    expect(tab("Alpha")).toHaveTextContent(/stop unconfirmed/i);
    expect(screen.getByText(/stop could not be confirmed/i)).toBeVisible();
    await act(async () => vi.advanceTimersByTimeAsync(10_000));
    expect(tab("Alpha")).toHaveTextContent(/stop unconfirmed/i);
  });

  it("restores the tab when an older host only acknowledges queuing End", async () => {
    const end = deferred<void>();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    const read = vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    const client = mount();
    close("Alpha");
    read.mockResolvedValue([rows[1]]);
    await act(async () => end.resolve());
    expect(tab("Alpha")).toHaveTextContent(/stop unconfirmed/i);
    expect(screen.getByText(/stop could not be confirmed/i)).toBeVisible();
    await act(async () => client.refetchQueries({ queryKey: active }));
    expect(tab("Alpha")).toHaveTextContent(/stop unconfirmed/i);
  });

  it("keeps an exited wrapper's tab gone after explicit confirmation", async () => {
    vi.useFakeTimers();
    const end = deferred<"terminal_exited">();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    const read = vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    mount();
    close("Alpha");
    read.mockResolvedValue([rows[1]]);
    await act(async () => vi.advanceTimersByTimeAsync(5_000));
    expect(tab("Alpha")).toBeNull();
    await act(async () => end.resolve("terminal_exited"));
    await act(async () => vi.advanceTimersByTimeAsync(45_000));
    expect(tab("Alpha")).toBeNull();
    expect(tab("Beta")).toBeVisible();
    expect(screen.queryByText(/stop could not be confirmed/i)).toBeNull();
  });

  it("commits a confirmed stop even if the archive refetch stalls", async () => {
    const end = deferred<"terminal_exited">();
    vi.spyOn(hostControl, "endSession").mockReturnValue(end.promise);
    const read = vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    const client = mount();
    close("Alpha");
    read.mockReturnValue(new Promise(() => {}));
    await act(async () => end.resolve("terminal_exited"));
    expect(
      client.getQueryData<typeof rows>(archive)?.find((s) => s.id === "alpha")
        ?.running,
    ).toBe(false);
    expect(tab("Alpha")).toBeNull();
    expect(tab("Beta")).toBeVisible();
  });

  it("closes two tabs independently while both deliveries are pending", async () => {
    const first = deferred<void>();
    const second = deferred<void>();
    const end = vi
      .spyOn(hostControl, "endSession")
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    vi.spyOn(hostControl, "privateRead").mockResolvedValue(rows);
    mount();
    close("Alpha");
    close("Beta");
    await act(async () => {});
    expect(end).toHaveBeenCalledTimes(2);
    expect(tab("Alpha")).toBeNull();
    expect(tab("Beta")).toBeNull();
    await act(async () => first.reject(new Error("delivery failed")));
    expect(tab("Alpha")).toBeVisible();
    expect(tab("Beta")).toBeNull();
    await act(async () => second.reject(new Error("delivery failed")));
  });

  it("joins a menu close with a close from the tab", async () => {
    const end = deferred<void>();
    const send = vi
      .spyOn(hostControl, "endSession")
      .mockReturnValue(end.promise);
    vi.spyOn(hostControl, "privateRead").mockResolvedValue([]);
    const buttonName = "End Alpha task";
    mount();
    const button = screen.getByRole("button", { name: buttonName });
    fireEvent.contextMenu(tab("Alpha")!);
    const item = screen.getByRole("menuitem", { name: "End session" });
    act(() => {
      fireEvent.click(button);
      fireEvent.click(item);
    });
    await act(async () => {});
    expect(send).toHaveBeenCalledTimes(1);
    expect(tab("Alpha")).toBeNull();
    await act(async () => end.reject(new Error("delivery refused")));
    expect(screen.getAllByText(/delivery refused/)).toHaveLength(1);
    expect(tab("Alpha")).toBeVisible();
  });
});

describe("vertical session tabs", () => {
  const rows = [
    {
      id: "one",
      title: "First session",
      agent: "claude",
      cwd: "/work/a",
      messages: 1,
      running: true,
      last_activity: null,
    },
    {
      id: "two",
      title: "Second session",
      agent: "opencode",
      cwd: "/work/b",
      messages: 2,
      running: true,
      last_activity: null,
    },
    {
      id: "three",
      title: "Third session",
      agent: "codex",
      cwd: "/work/c",
      messages: 3,
      running: true,
      last_activity: null,
    },
  ];

  afterEach(() => {
    localStorage.clear();
    navigate.mockReset();
    vi.restoreAllMocks();
  });

  it("renders a vertical tablist, switches sessions, and collapses/expands with persistence", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <PrivateSessionTabs
        sessions={rows}
        hostId="host"
        currentId="one"
        orientation="vertical"
        side="left"
      />,
      { route: "/private/one?fullscreen=1" },
    );

    const rail = screen.getByTestId("live-terminal-tabs-rail");
    expect(rail).toHaveAttribute("data-side", "left");
    const tablist = within(rail).getByRole("tablist", {
      name: "Live sessions",
    });
    expect(tablist).toHaveAttribute("aria-orientation", "vertical");

    // Clicking an inactive tab navigates while preserving fullscreen.
    await user.click(screen.getByRole("tab", { name: /Second session/i }));
    expect(navigate).toHaveBeenCalledWith("/private/two?fullscreen=1");

    // Collapsing persists to localStorage, hides the resize separator and close
    // buttons, and keeps compact numbered tabs clickable by name.
    const collapseBtn = screen.getByRole("button", {
      name: "Collapse session tabs",
    });
    expect(collapseBtn).toHaveAttribute("aria-expanded", "true");
    expect(
      screen.getByRole("separator", { name: "Resize session tabs" }),
    ).toBeInTheDocument();

    await user.click(collapseBtn);
    expect(localStorage.getItem(VERTICAL_TABS_COLLAPSED_KEY)).toBe("true");
    expect(
      screen.queryByRole("separator", { name: "Resize session tabs" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "End First session" }),
    ).not.toBeInTheDocument();

    const expandBtn = screen.getByRole("button", {
      name: "Expand session tabs",
    });
    expect(expandBtn).toHaveAttribute("aria-expanded", "false");

    await user.click(screen.getByRole("tab", { name: "Third session" }));
    expect(navigate).toHaveBeenLastCalledWith("/private/three?fullscreen=1");

    // Expanding restores the full list and persists false.
    await user.click(expandBtn);
    expect(localStorage.getItem(VERTICAL_TABS_COLLAPSED_KEY)).toBe("false");
    expect(
      screen.getByRole("separator", { name: "Resize session tabs" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "End First session" }),
    ).toBeInTheDocument();
  });

  it("resizes via pointer drag on left and right sides, keyboard, and double-click reset", () => {
    const { unmount } = renderWithProviders(
      <PrivateSessionTabs
        sessions={rows}
        hostId="host"
        currentId="one"
        orientation="vertical"
        side="left"
      />,
    );

    const aside = () => screen.getByRole("complementary", { name: "Session tabs" });
    const separator = () =>
      screen.getByRole("separator", { name: "Resize session tabs" });

    expect(aside()).toHaveStyle({ width: `${VERTICAL_TABS_DEFAULT_WIDTH}px` });

    // Dragging right widens a left-side sidebar; unrelated pointers are ignored.
    fireEvent.pointerDown(separator(), {
      button: 0,
      clientX: 240,
      pointerId: 1,
    });
    fireEvent.pointerMove(window, { clientX: 400, pointerId: 2 });
    fireEvent.pointerUp(window, { pointerId: 2 });
    expect(aside()).toHaveStyle({ width: `${VERTICAL_TABS_DEFAULT_WIDTH}px` });
    fireEvent.pointerMove(window, { clientX: 300, pointerId: 1 });
    fireEvent.pointerUp(window, { pointerId: 1 });
    expect(aside()).toHaveStyle({ width: "300px" });
    expect(localStorage.getItem(VERTICAL_TABS_WIDTH_KEY)).toBe("300");

    // Keyboard Home clamps to min; ArrowRight widens; double-click resets to 240.
    fireEvent.keyDown(separator(), { key: "Home" });
    expect(aside()).toHaveStyle({ width: `${VERTICAL_TABS_MIN_WIDTH}px` });
    fireEvent.keyDown(separator(), { key: "ArrowRight" });
    expect(aside()).toHaveStyle({ width: `${VERTICAL_TABS_MIN_WIDTH + 16}px` });
    fireEvent.doubleClick(separator());
    expect(aside()).toHaveStyle({ width: `${VERTICAL_TABS_DEFAULT_WIDTH}px` });
    expect(localStorage.getItem(VERTICAL_TABS_WIDTH_KEY)).toBe(
      String(VERTICAL_TABS_DEFAULT_WIDTH),
    );

    // On the right side, dragging LEFT (negative deltaX) widens the sidebar.
    unmount();
    renderWithProviders(
      <PrivateSessionTabs
        sessions={rows}
        hostId="host"
        currentId="one"
        orientation="vertical"
        side="right"
      />,
    );
    expect(screen.getByTestId("live-terminal-tabs-rail")).toHaveAttribute(
      "data-side",
      "right",
    );
    fireEvent.pointerDown(separator(), {
      button: 0,
      clientX: 800,
      pointerId: 7,
    });
    fireEvent.pointerMove(window, { clientX: 740, pointerId: 7 });
    fireEvent.pointerUp(window, { pointerId: 7 });
    expect(aside()).toHaveStyle({ width: "300px" });
    expect(localStorage.getItem(VERTICAL_TABS_WIDTH_KEY)).toBe("300");
  });

  it("handles persisted collapsed state, invalid stored widths, viewport clamping, and unmount during drag", () => {
    const originalInnerWidth = window.innerWidth;
    try {
      // Invalid stored width falls back to default; persisted collapsed=true restores collapsed.
      localStorage.setItem(VERTICAL_TABS_WIDTH_KEY, "not-a-number");
      localStorage.setItem(VERTICAL_TABS_COLLAPSED_KEY, "true");
      const { unmount } = renderWithProviders(
        <PrivateSessionTabs
          sessions={rows}
          hostId="host"
          currentId="one"
          orientation="vertical"
          side="left"
        />,
      );
      expect(
        screen.getByRole("button", { name: "Expand session tabs" }),
      ).toHaveAttribute("aria-expanded", "false");
      unmount();

      // Out-of-range stored width clamps to viewport 40% cap, and shrinking the
      // viewport re-clamps width and updates aria-valuemax.
      Object.defineProperty(window, "innerWidth", {
        configurable: true,
        value: 1200,
      });
      localStorage.setItem(VERTICAL_TABS_COLLAPSED_KEY, "false");
      localStorage.setItem(VERTICAL_TABS_WIDTH_KEY, "9999");
      const view = renderWithProviders(
        <PrivateSessionTabs
          sessions={rows}
          hostId="host"
          currentId="one"
          orientation="vertical"
          side="left"
        />,
      );
      const aside = screen.getByRole("complementary", { name: "Session tabs" });
      const separator = screen.getByRole("separator", {
        name: "Resize session tabs",
      });
      expect(aside).toHaveStyle({ width: "420px" });
      expect(separator).toHaveAttribute("aria-valuemax", "420");

      Object.defineProperty(window, "innerWidth", {
        configurable: true,
        value: 800,
      });
      act(() => {
        window.dispatchEvent(new Event("resize"));
      });
      expect(aside).toHaveStyle({ width: "320px" });
      expect(separator).toHaveAttribute("aria-valuemax", "320");

      // Unmounting mid-drag removes window listeners cleanly without writing.
      localStorage.removeItem(VERTICAL_TABS_WIDTH_KEY);
      fireEvent.pointerDown(separator, {
        button: 0,
        clientX: 320,
        pointerId: 9,
      });
      view.unmount();
      fireEvent.pointerMove(window, { clientX: 200, pointerId: 9 });
      fireEvent.pointerUp(window, { pointerId: 9 });
      expect(localStorage.getItem(VERTICAL_TABS_WIDTH_KEY)).toBeNull();
    } finally {
      Object.defineProperty(window, "innerWidth", {
        configurable: true,
        value: originalInnerWidth,
      });
    }
  });

  it("reorders vertical tabs with Alt+ArrowDown/Up and vertical drag-and-drop", async () => {
    renderWithProviders(
      <PrivateSessionTabs
        sessions={rows}
        hostId="host"
        currentId="one"
        orientation="vertical"
        side="left"
      />,
    );

    const names = () =>
      screen.getAllByRole("tab").map((el) => el.title.split("\n")[0]);

    expect(names()).toEqual([
      "First session",
      "Second session",
      "Third session",
    ]);

    // Alt+ArrowDown moves the first tab down one slot.
    fireEvent.keyDown(screen.getByRole("tab", { name: /First session/i }), {
      key: "ArrowDown",
      altKey: true,
    });
    await waitFor(() =>
      expect(names()).toEqual([
        "Second session",
        "First session",
        "Third session",
      ]),
    );

    // Dragging Third session above the vertical midpoint of Second session moves it to the top.
    const thirdRow = screen
      .getByRole("tab", { name: /Third session/i })
      .closest("[draggable]") as HTMLElement;
    const secondRow = screen
      .getByRole("tab", { name: /Second session/i })
      .closest("[draggable]") as HTMLElement;
    vi.spyOn(secondRow, "getBoundingClientRect").mockReturnValue({
      top: 100,
      bottom: 140,
      height: 40,
      left: 0,
      right: 200,
      width: 200,
      x: 0,
      y: 100,
      toJSON: () => ({}),
    });

    const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
    fireEvent.dragStart(thirdRow, { dataTransfer });
    fireEvent.dragOver(secondRow, { clientX: 50, clientY: 110 });
    fireEvent.drop(secondRow, { clientX: 50, clientY: 110 });
    fireEvent.dragEnd(thirdRow);

    await waitFor(() =>
      expect(names()).toEqual([
        "Third session",
        "Second session",
        "First session",
      ]),
    );
  });
});

describe("PrivateSessionTabs project tab groups", () => {
  const sampleProjects = [
    {
      id: "proj-beta",
      name: "Beta Rollout",
      description: null,
      color: "emerald" as const,
      owner_email: null,
      session_count: 2,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-10T00:00:00Z",
    },
    {
      id: "proj-alpha",
      name: "Alpha UI",
      description: null,
      color: "blue" as const,
      owner_email: null,
      session_count: 1,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-10T00:00:00Z",
    },
  ];

  const groupedSessions = [
    {
      id: "s-ungrouped",
      agent: "claude",
      cwd: "/work/misc",
      title: "Ad-hoc notes",
      messages: 2,
      last_activity: "2026-12-10T10:00:00Z",
      running: true,
      project_id: null,
    },
    {
      id: "s-beta-1",
      agent: "opencode",
      cwd: "/work/platform",
      title: "RisingWave check",
      messages: 5,
      last_activity: "2026-12-10T11:00:00Z",
      running: true,
      project_id: "proj-beta",
    },
    {
      id: "s-alpha-1",
      agent: "codex",
      cwd: "/work/ui",
      title: "Tab groups layout",
      messages: 3,
      last_activity: "2026-12-10T12:00:00Z",
      running: true,
      project_id: "proj-alpha",
    },
    {
      id: "s-beta-2",
      agent: "claude",
      cwd: "/work/deploy",
      title: "ArgoCD rollout",
      messages: 4,
      last_activity: "2026-12-10T11:30:00Z",
      running: true,
      project_id: "proj-beta",
    },
  ];

  afterEach(() => {
    localStorage.removeItem(TAB_GROUPS_COLLAPSED_KEY);
    localStorage.removeItem(TODO_SESSIONS_KEY);
    localStorage.removeItem(VERTICAL_TABS_COLLAPSED_KEY);
    vi.restoreAllMocks();
  });

  it("starts a session on the right-clicked project's host and opens it in fullscreen", async () => {
    navigate.mockClear();
    vi.spyOn(privateProjects, "list").mockResolvedValue(sampleProjects);
    vi.spyOn(api, "getUserSettings").mockResolvedValue({
      container_paths: [],
      default_agent: "opencode",
    });
    const launch = vi.spyOn(hostControl, "startSession").mockResolvedValue({
      delivered: true,
      sessionId: "new-session",
    });
    vi.spyOn(hostControl, "privateRead").mockResolvedValue([
      groupedSessions[1],
      { ...groupedSessions[1], id: "new-session", project_id: null },
    ]);
    const assign = vi.spyOn(privateProjects, "assign").mockResolvedValue({
      project_id: "proj-beta",
    });
    renderWithProviders(
      <PrivateSessionTabs
        sessions={[groupedSessions[2]]}
        hostId="host-a"
        currentId="s-alpha-1"
        otherHosts={[
          { hostId: "host-b", label: "Coder", sessions: [groupedSessions[1]] },
        ]}
        orientation="vertical"
      />,
      { route: "/private/s-alpha-1?fullscreen=1&host=host-a" },
    );

    const header = await screen.findByRole("button", {
      name: "Collapse Beta Rollout group",
    });
    header.focus();
    fireEvent.keyDown(header, { key: "F10", shiftKey: true });
    expect(
      await screen.findByRole("menuitem", { name: "New session in project" }),
    ).toBeVisible();
    await userEvent.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();

    fireEvent.contextMenu(header, { clientX: 10, clientY: 10 });
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "New session in project" }),
    );

    await waitFor(() =>
      expect(navigate).toHaveBeenCalledWith(
        "/private/new-session?host=host-b&fullscreen=1",
        { state: { fitNewSession: "new-session" } },
      ),
    );
    expect(launch).toHaveBeenCalledExactlyOnceWith(
      "opencode",
      undefined,
      "host-b",
    );
    expect(assign).toHaveBeenCalledExactlyOnceWith(
      "host-b",
      "new-session",
      "proj-beta",
    );
  });

  it("groups a shared project across hosts and starts on a chosen linked machine with no open tabs", async () => {
    const mac = { id: "A".repeat(43), key: "a", label: "MacBook" };
    const coder = { id: "B".repeat(43), key: "b", label: "Coder" };
    const guest = { id: "G".repeat(43), key: "g", label: "Colleague", addedAt: 1 };
    const email = "member@example.com";
    const project = sampleProjects[1];
    localStorage.setItem("conversations.hosts", JSON.stringify({ hosts: [mac, coder] }));
    localStorage.setItem("conversations.shared-hosts", JSON.stringify([guest]));
    vi.spyOn(api, "authConfig").mockResolvedValue({
      google_enabled: false, password_enabled: true, user: { email, display_name: null },
    });
    vi.spyOn(api, "projects").mockResolvedValue([project]);
    vi.spyOn(api, "getProject").mockResolvedValue({
      project, sessions: [], viewer_role: "member",
      hosts: [mac, coder, guest].map((host) => ({
        host_id: host.id, label: host.label, host_descriptor: host.key,
        linked_at: project.created_at,
        owner_email: host === guest ? "colleague@example.com" : email,
      })),
    });
    vi.spyOn(privateProjects, "list").mockResolvedValue([project]);
    vi.spyOn(privateProjects, "listShared").mockResolvedValue([]);
    vi.spyOn(api, "getUserSettings").mockResolvedValue({ container_paths: [] });
    const launch = vi.spyOn(hostControl, "startSession").mockResolvedValue({
      delivered: true, sessionId: "new-session",
    });
    vi.spyOn(hostControl, "privateRead").mockImplementation(async (hostId) =>
      hostId === coder.id ? [{ ...groupedSessions[0], id: "new-session" }] : [],
    );
    const assign = vi.spyOn(privateProjects, "assign").mockResolvedValue({
      project_id: project.id,
    });
    const origin = groupedSessions[2];
    const guestSession = { ...groupedSessions[1], project_id: project.id };
    try {
      renderWithProviders(
        <PrivateSessionTabs
          sessions={[guestSession]}
          hostId={guest.id}
          hostLabel={guest.label}
          currentId={guestSession.id}
          otherHosts={[{ hostId: mac.id, label: mac.label, sessions: [origin] }]}
          orientation="vertical"
        />,
      );
      await waitFor(() => {
        const group = within(screen.getByTestId("tab-group-proj-alpha"));
        expect(group.getAllByRole("tab")).toHaveLength(2);
        expect(group.getByRole("link", { name: "Open project Alpha UI" }))
          .toHaveAttribute("href", "/projects/proj-alpha");
      });
      fireEvent.contextMenu(screen.getByRole("button", { name: "Collapse Alpha UI group" }));
      await userEvent.click(await screen.findByRole("menuitem", { name: "New session in project" }));
      const picker = within(await screen.findByRole("dialog", { name: "New session in Alpha UI" }));
      expect(picker.getByRole("button", { name: mac.label })).toBeVisible();
      expect(picker.queryByRole("button", { name: guest.label })).not.toBeInTheDocument();
      expect(launch).not.toHaveBeenCalled();
      await userEvent.click(picker.getByRole("button", { name: coder.label }));
      await waitFor(() => expect(assign).toHaveBeenCalledWith(coder.id, "new-session", project.id));
      expect(launch).toHaveBeenCalledExactlyOnceWith("claude", undefined, coder.id);
    } finally {
      localStorage.removeItem("conversations.hosts");
      localStorage.removeItem("conversations.shared-hosts");
    }
  });

  it("shows live shared projects from another host without offering a session launch there", async () => {
    const guest = "g".repeat(43);
    localStorage.setItem(
      "conversations.shared-hosts",
      JSON.stringify([{ id: guest, key: "k", label: "Colleague", addedAt: 1 }]),
    );
    const read = vi.spyOn(hostControl, "privateRead").mockImplementation(
      async (hostId) =>
        (hostId === guest ? [groupedSessions[1]] : []) as never,
    );
    const listShared = vi
      .spyOn(privateProjects, "listShared")
      .mockResolvedValue([sampleProjects[0]]);
    try {
      renderWithProviders(
        <AllHostSessionTabs
          sessions={[groupedSessions[0]]}
          hostId="host-a"
          currentId="s-ungrouped"
          orientation="vertical"
        />,
      );
      const project = await screen.findByTestId("tab-group-proj-beta");
      expect(read).toHaveBeenCalledWith(guest, expect.any(Function), {
        allowUnlock: false,
      });
      expect(listShared).toHaveBeenCalledWith(guest);
      expect(
        within(project).getByRole("tab", { name: /RisingWave check/ }),
      ).toBeVisible();
      expect(
        within(project).getByRole("link", { name: "Open project Beta Rollout" }),
      ).toHaveAttribute("href", `/shared/project/proj-beta?host=${guest}`);
      fireEvent.contextMenu(
        within(project).getByRole("button", {
          name: "Collapse Beta Rollout group",
        }),
      );
      expect(
        screen.queryByRole("menuitem", { name: "New session in project" }),
      ).not.toBeInTheDocument();
    } finally {
      localStorage.removeItem("conversations.shared-hosts");
    }
  });

  it("renders project groups first (sorted) with Ungrouped below, links to project overview, and persists group collapse in vertical rail", async () => {
    const listSpy = vi
      .spyOn(privateProjects, "list")
      .mockResolvedValue(sampleProjects);

    const view = renderWithProviders(
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="vertical"
        side="right"
      />,
    );

    expect(await screen.findByTestId("tab-group-proj-alpha")).toBeVisible();
    expect(screen.getByTestId("tab-group-proj-beta")).toBeVisible();
    expect(screen.getByTestId("tab-group-ungrouped")).toBeVisible();

    // Project groups come first (Alpha UI, Beta Rollout), Ungrouped last.
    const names = () =>
      screen.getAllByRole("tab").map((el) => el.title.split("\n")[0]);
    expect(names()).toEqual([
      "Tab groups layout",
      "RisingWave check",
      "ArgoCD rollout",
      "Ad-hoc notes",
    ]);

    // Direct project overview links point to `/projects/private/:hostId/:projectId`.
    expect(
      screen.getByRole("link", { name: "Open project Alpha UI" }),
    ).toHaveAttribute("href", "/projects/private/host-a/proj-alpha");
    expect(
      screen.getByRole("link", { name: "Open project Beta Rollout" }),
    ).toHaveAttribute("href", "/projects/private/host-a/proj-beta");

    // Collapsing Alpha UI hides its tab, shows an active indicator dot, and persists.
    await userEvent.click(
      screen.getByRole("button", { name: "Collapse Alpha UI group" }),
    );
    expect(screen.queryByRole("tab", { name: /Tab groups layout/i })).toBeNull();
    expect(
      within(screen.getByTestId("tab-group-proj-alpha")).getByLabelText(
        "Contains active session",
      ),
    ).toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(TAB_GROUPS_COLLAPSED_KEY)!)).toEqual([
      "host-a:proj-alpha",
    ]);

    // Remount preserves collapsed state.
    view.unmount();
    renderWithProviders(
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="vertical"
        side="right"
      />,
    );
    await screen.findByTestId("tab-group-proj-alpha");
    expect(screen.queryByRole("tab", { name: /Tab groups layout/i })).toBeNull();
    expect(listSpy).toHaveBeenCalledWith("host-a");
  });

  it("shows left-edge color accent bars and project tooltips in the collapsed 44px vertical strip", async () => {
    vi.spyOn(privateProjects, "list").mockResolvedValue(sampleProjects);
    localStorage.setItem(VERTICAL_TABS_COLLAPSED_KEY, "true");

    renderWithProviders(
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="vertical"
        side="left"
      />,
    );

    expect(
      await screen.findByTestId("collapsed-tab-accent-s-alpha-1"),
    ).toHaveClass("bg-blue-400");
    expect(screen.getByTestId("collapsed-tab-accent-s-beta-1")).toHaveClass(
      "bg-emerald-400",
    );
    expect(screen.queryByTestId("collapsed-tab-accent-s-ungrouped")).toBeNull();
    expect(
      screen.getByRole("tab", { name: "Tab groups layout" }),
    ).toHaveAttribute("title", expect.stringContaining("Project: Alpha UI"));
  });

  it("moves a project session into TODO, restores it after reload, and returns it to its project", async () => {
    vi.spyOn(privateProjects, "list").mockResolvedValue(sampleProjects);
    const assign = vi.spyOn(privateProjects, "assign");
    const tabs = (
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="vertical"
      />
    );
    const view = renderWithProviders(tabs);

    const project = await screen.findByTestId("tab-group-proj-alpha");
    const todo = screen.getByTestId("tab-group-todo");
    const name = /Tab groups layout/;
    const row = within(project)
      .getByRole("tab", { name })
      .closest("[draggable]") as HTMLElement;
    const header = within(todo).getByRole("button", {
      name: "Collapse TODO group",
    });

    expect(within(todo).queryByRole("link")).toBeNull();
    fireEvent.dragStart(row, {
      dataTransfer: { setData: vi.fn(), effectAllowed: "" },
    });
    fireEvent.dragOver(header);
    fireEvent.drop(header);
    expect(await within(todo).findByRole("tab", { name })).toBeVisible();
    expect(screen.queryByTestId("tab-group-proj-alpha")).toBeNull();

    view.unmount();
    renderWithProviders(tabs);
    const savedTodo = screen.getByTestId("tab-group-todo");
    await userEvent.click(
      within(savedTodo).getByRole("button", { name: "Collapse TODO group" }),
    );
    expect(within(savedTodo).queryByRole("tab", { name })).toBeNull();
    await userEvent.click(
      within(savedTodo).getByRole("button", { name: "Expand TODO group" }),
    );

    fireEvent.contextMenu(within(savedTodo).getByRole("tab", { name }));
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Remove from TODO" }),
    );
    const restoredProject = await screen.findByTestId("tab-group-proj-alpha");
    expect(within(restoredProject).getByRole("tab", { name })).toBeVisible();
    expect(assign).not.toHaveBeenCalled();
  });

  it("moves an ungrouped session to TODO from its session menu", async () => {
    renderWithProviders(
      <PrivateSessionTabs
        sessions={[groupedSessions[0]]}
        hostId="host-a"
        currentId="s-ungrouped"
        orientation="vertical"
      />,
    );
    const name = /Ad-hoc notes/;
    const ungrouped = screen.getByTestId("tab-group-ungrouped");
    fireEvent.keyDown(within(ungrouped).getByRole("tab", { name }), {
      key: "F10",
      shiftKey: true,
    });
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Move to TODO" }),
    );
    const todo = screen.getByTestId("tab-group-todo");
    expect(within(todo).getByRole("tab", { name })).toBeVisible();
    expect(screen.queryByTestId("tab-group-ungrouped")).toBeNull();
  });

  it("assigns a dragged tab to another project group or Ungrouped via drag-and-drop", async () => {
    vi.spyOn(privateProjects, "list").mockResolvedValue(sampleProjects);
    const assignSpy = vi
      .spyOn(privateProjects, "assign")
      .mockResolvedValue({ project_id: "proj-alpha" });

    renderWithProviders(
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="vertical"
        side="right"
      />,
    );

    await screen.findByTestId("tab-group-proj-alpha");

    const ungroupedRow = screen
      .getByRole("tab", { name: /Ad-hoc notes/i })
      .closest("[draggable]") as HTMLElement;
    const alphaHeader = within(
      screen.getByTestId("tab-group-proj-alpha"),
    ).getByRole("button", { name: "Collapse Alpha UI group" })
      .parentElement as HTMLElement;

    const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
    fireEvent.dragStart(ungroupedRow, { dataTransfer });
    fireEvent.dragOver(alphaHeader);
    fireEvent.drop(alphaHeader);
    fireEvent.dragEnd(ungroupedRow);

    await waitFor(() =>
      expect(assignSpy).toHaveBeenCalledWith(
        "host-a",
        "s-ungrouped",
        "proj-alpha",
      ),
    );

    // Dragging a grouped tab onto the Ungrouped header unassigns it.
    assignSpy.mockClear();
    const betaRow = screen
      .getByRole("tab", { name: /RisingWave check/i })
      .closest("[draggable]") as HTMLElement;
    const ungroupedHeader = within(
      screen.getByTestId("tab-group-ungrouped"),
    ).getByRole("button", { name: "Collapse Ungrouped group" })
      .parentElement as HTMLElement;

    fireEvent.dragStart(betaRow, { dataTransfer });
    fireEvent.dragOver(ungroupedHeader);
    fireEvent.drop(ungroupedHeader);
    fireEvent.dragEnd(betaRow);

    await waitFor(() =>
      expect(assignSpy).toHaveBeenCalledWith("host-a", "s-beta-1", null),
    );
  });

  it("blocks cross-host drag assignment between projects on different hosts", async () => {
    vi.spyOn(privateProjects, "list").mockImplementation(async (hostId) =>
      hostId === "host-a" ? [sampleProjects[0]] : [sampleProjects[1]],
    );
    const assignSpy = vi
      .spyOn(privateProjects, "assign")
      .mockResolvedValue({ project_id: "proj-alpha" });

    renderWithProviders(
      <PrivateSessionTabs
        sessions={[groupedSessions[1]]}
        hostId="host-a"
        hostLabel="MacBook"
        currentId="s-beta-1"
        otherHosts={[
          {
            hostId: "host-b",
            label: "Coder",
            sessions: [groupedSessions[2]],
          },
        ]}
        orientation="vertical"
        side="right"
      />,
    );

    await screen.findByTestId("tab-group-proj-alpha");
    await screen.findByTestId("tab-group-proj-beta");

    const hostATab = screen
      .getByRole("tab", { name: /RisingWave check/i })
      .closest("[draggable]") as HTMLElement;
    const hostBHeader = within(
      screen.getByTestId("tab-group-proj-alpha"),
    ).getByRole("button", { name: "Collapse Alpha UI group" })
      .parentElement as HTMLElement;

    const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
    fireEvent.dragStart(hostATab, { dataTransfer });
    fireEvent.dragOver(hostBHeader);
    fireEvent.drop(hostBHeader);
    fireEvent.dragEnd(hostATab);

    expect(assignSpy).not.toHaveBeenCalled();
  });

  it("promotes a private project on cross-host drop and groups both tabs", async () => {
    const user = userEvent.setup();
    const mac = { id: "A".repeat(43), key: "a", label: "MacBook" };
    const coder = { id: "B".repeat(43), key: "b", label: "Coder" };
    const email = "owner@example.com";
    localStorage.setItem("conversations.hosts", JSON.stringify({ hosts: [mac, coder] }));
    const project = { ...sampleProjects[1], owner_email: email };
    const source = { ...groupedSessions[0] };
    const origin = groupedSessions[2];
    const linked: import("@/lib/types").ProjectHost[] = [];
    function link(host: typeof mac) {
      const row = {
        host_id: host.id, owner_email: email, host_descriptor: host.key,
        label: host.label, linked_at: project.created_at,
      };
      linked.push(row);
      return row;
    }
    vi.spyOn(api, "authConfig").mockResolvedValue({
      google_enabled: false, password_enabled: true, user: { email, display_name: null },
    });
    vi.spyOn(api, "projects").mockImplementation(async () => linked.length ? [project] : []);
    vi.spyOn(api, "getProject").mockImplementation(async () => ({ project, hosts: [...linked], sessions: [] }));
    vi.spyOn(privateProjects, "shareClaim").mockResolvedValue({ host_key: "a", op: "claim", sig: "signature" });
    const promote = vi.spyOn(api, "createSharedProject").mockImplementation(async () => {
      link(mac);
      return project;
    });
    const linkHost = vi.spyOn(api, "linkProjectHost").mockImplementation(async () => link(coder));
    let createdOnCoder = false;
    vi.spyOn(privateProjects, "list").mockImplementation(async (id) => id === mac.id || createdOnCoder ? [project] : []);
    const create = vi.spyOn(privateProjects, "create").mockImplementation(async () => {
      createdOnCoder = true;
      return project;
    });
    const assign = vi.spyOn(privateProjects, "assign").mockImplementation(async (_host, _session, id) => {
      source.project_id = id;
      return { project_id: id };
    });

    try {
      renderWithProviders(
        <PrivateSessionTabs
          sessions={[origin]}
          hostId={mac.id}
          hostLabel={mac.label}
          currentId={origin.id}
          otherHosts={[{ hostId: coder.id, label: coder.label, sessions: [source] }]}
          orientation="vertical"
        />,
      );
      await waitFor(() => expect(api.projects).toHaveBeenCalled());
      const header = within(await screen.findByTestId("tab-group-proj-alpha"))
        .getByRole("button", { name: "Collapse Alpha UI group" });
      const tab = screen.getByRole("tab", { name: /Ad-hoc notes/i }).closest("[draggable]")!;
      const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
      fireEvent.dragStart(tab, { dataTransfer });
      fireEvent.dragOver(header, { dataTransfer });
      fireEvent.drop(header, { dataTransfer });

      expect(await screen.findByRole("dialog", { name: /Use Alpha UI across machines/ })).toBeVisible();
      expect(promote).not.toHaveBeenCalled();
      expect(assign).not.toHaveBeenCalled();
      await user.click(screen.getByRole("button", { name: "Move session" }));

      await waitFor(() => expect(assign).toHaveBeenCalledWith(coder.id, source.id, project.id));
      expect(privateProjects.shareClaim).toHaveBeenCalledWith(mac.id, project.id, email);
      expect(linkHost).toHaveBeenCalledWith(project.id, expect.stringContaining(coder.key), coder.label);
      expect(create).toHaveBeenCalledWith(coder.id, expect.objectContaining({ id: project.id }));
      await waitFor(() => {
        const group = within(screen.getByTestId("tab-group-proj-alpha"));
        expect(group.getByRole("tab", { name: /Ad-hoc notes/i })).toBeVisible();
        expect(group.getByRole("tab", { name: /Tab groups layout/i })).toBeVisible();
        expect(group.getByRole("link", { name: "Open project Alpha UI" }))
          .toHaveAttribute("href", "/projects/proj-alpha");
      });
      await user.click(screen.getByRole("tab", { name: /Ad-hoc notes/i }));
      expect(navigate).toHaveBeenLastCalledWith(`/private/${source.id}?host=${coder.id}`);
    } finally {
      localStorage.removeItem("conversations.hosts");
    }
  });

  it("groups a colleague host's granted project through the guest-readable list", async () => {
    const guestHost = "G".repeat(43);
    localStorage.setItem(
      "conversations.shared-hosts",
      JSON.stringify([
        { id: guestHost, key: "k", label: "Colleague", addedAt: 1 },
      ]),
    );
    const ownerList = vi
      .spyOn(privateProjects, "list")
      .mockRejectedValue(new Error("refused"));
    const sharedList = vi
      .spyOn(privateProjects, "listShared")
      .mockResolvedValue([sampleProjects[1]]);

    renderWithProviders(
      <PrivateSessionTabs
        sessions={[groupedSessions[2]]}
        hostId={guestHost}
        currentId="s-alpha-1"
        orientation="vertical"
        side="right"
      />,
    );

    expect(await screen.findByTestId("tab-group-proj-alpha")).toBeVisible();
    expect(sharedList).toHaveBeenCalledWith(guestHost);
    expect(ownerList).not.toHaveBeenCalled();
    expect(
      screen.getByRole("link", { name: "Open project Alpha UI" }),
    ).toHaveAttribute(
      "href",
      `/shared/project/proj-alpha?host=${guestHost}`,
    );
    localStorage.removeItem("conversations.shared-hosts");
  });

  it("keeps guest tabs reorderable but offers no project reassignment by drag", async () => {
    const guestHost = "H".repeat(43);
    localStorage.setItem(
      "conversations.shared-hosts",
      JSON.stringify([
        { id: guestHost, key: "k", label: "Colleague", addedAt: 1 },
      ]),
    );
    try {
      vi.spyOn(privateProjects, "listShared").mockResolvedValue(
        sampleProjects,
      );
      const assignSpy = vi
        .spyOn(privateProjects, "assign")
        .mockResolvedValue({ project_id: "proj-alpha" });

      renderWithProviders(
        <PrivateSessionTabs
          sessions={groupedSessions}
          hostId={guestHost}
          currentId="s-alpha-1"
          orientation="vertical"
          side="right"
        />,
      );

      const alphaGroup = await screen.findByTestId("tab-group-proj-alpha");
      const betaGroup = screen.getByTestId("tab-group-proj-beta");
      const tabNames = (group: HTMLElement) =>
        within(group)
          .getAllByRole("tab")
          .map((el) => el.title.split("\n")[0]);
      expect(tabNames(betaGroup)).toEqual(["RisingWave check", "ArgoCD rollout"]);

      const rowOf = (name: RegExp) =>
        screen.getByRole("tab", { name }).closest("[draggable]") as HTMLElement;
      const checkRow = rowOf(/RisingWave check/i);
      const argoRow = rowOf(/ArgoCD rollout/i);
      expect(checkRow).toHaveAttribute("draggable", "true");
      vi.spyOn(checkRow, "getBoundingClientRect").mockReturnValue({
        top: 100,
        bottom: 140,
        height: 40,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: 100,
        toJSON: () => ({}),
      });

      const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
      fireEvent.dragStart(argoRow, { dataTransfer });
      fireEvent.dragOver(checkRow, { clientX: 50, clientY: 110 });
      fireEvent.drop(checkRow, { clientX: 50, clientY: 110 });
      fireEvent.dragEnd(argoRow);
      await waitFor(() =>
        expect(tabNames(screen.getByTestId("tab-group-proj-beta"))).toEqual([
          "ArgoCD rollout",
          "RisingWave check",
        ]),
      );

      const alphaHeader = within(alphaGroup).getByRole("button", {
        name: "Collapse Alpha UI group",
      }).parentElement as HTMLElement;
      fireEvent.dragStart(rowOf(/RisingWave check/i), { dataTransfer });
      expect(screen.queryByTestId("tab-group-drop-ungroup")).toBeNull();
      // fireEvent returns false when the handler called preventDefault (drop accepted).
      expect(fireEvent.dragOver(alphaHeader)).toBe(true);
      fireEvent.drop(alphaHeader);
      fireEvent.dragEnd(rowOf(/RisingWave check/i));
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20));
      });
      expect(assignSpy).not.toHaveBeenCalled();

      fireEvent.contextMenu(
        screen.getByRole("tab", { name: /RisingWave check/i }),
        { clientX: 10, clientY: 10 },
      );
      expect(
        await screen.findByRole("menuitem", { name: "Rename session" }),
      ).toBeInTheDocument();
      expect(screen.queryByRole("menuitem", { name: "Project" })).toBeNull();
    } finally {
      localStorage.removeItem("conversations.shared-hosts");
    }
  });

  it("treats a host that is both paired and shared as an owner host", async () => {
    const bothHost = "P".repeat(43);
    localStorage.setItem(
      "conversations.shared-hosts",
      JSON.stringify([
        { id: bothHost, key: "k", label: "Colleague", addedAt: 1 },
      ]),
    );
    localStorage.setItem(
      "conversations.hosts",
      JSON.stringify({
        hosts: [{ id: bothHost, label: "Mine" }],
        active: bothHost,
      }),
    );
    try {
      const ownerList = vi
        .spyOn(privateProjects, "list")
        .mockResolvedValue([sampleProjects[1]]);
      const sharedList = vi
        .spyOn(privateProjects, "listShared")
        .mockRejectedValue(new Error("must not be called"));

      renderWithProviders(
        <PrivateSessionTabs
          sessions={[groupedSessions[2]]}
          hostId={bothHost}
          currentId="s-alpha-1"
          orientation="vertical"
          side="right"
        />,
      );

      expect(await screen.findByTestId("tab-group-proj-alpha")).toBeVisible();
      expect(ownerList).toHaveBeenCalledWith(bothHost);
      expect(sharedList).not.toHaveBeenCalled();
      expect(
        screen.getByRole("link", { name: "Open project Alpha UI" }),
      ).toHaveAttribute(
        "href",
        `/projects/private/${bothHost}/proj-alpha`,
      );
    } finally {
      localStorage.removeItem("conversations.shared-hosts");
      localStorage.removeItem("conversations.hosts");
    }
  });

  it("keeps ?host= when switching between tabs on a guest host with no paired hosts", async () => {
    const guestHost = "J".repeat(43);
    localStorage.setItem(
      "conversations.shared-hosts",
      JSON.stringify([
        { id: guestHost, key: "k", label: "Colleague", addedAt: 1 },
      ]),
    );
    navigate.mockClear();
    try {
      vi.spyOn(privateProjects, "listShared").mockResolvedValue([]);
      renderWithProviders(
        <PrivateSessionTabs
          sessions={[groupedSessions[0], groupedSessions[2]]}
          hostId={guestHost}
          currentId="s-alpha-1"
          orientation="vertical"
          side="right"
        />,
      );
      await userEvent.click(screen.getByRole("tab", { name: /Ad-hoc notes/i }));
      expect(navigate).toHaveBeenLastCalledWith(
        `/private/s-ungrouped?host=${guestHost}`,
      );
    } finally {
      localStorage.removeItem("conversations.shared-hosts");
    }
  });

  it("renders compact Chrome-style collapsible project pills in horizontal mode", async () => {
    vi.spyOn(privateProjects, "list").mockResolvedValue(sampleProjects);
    const assignSpy = vi
      .spyOn(privateProjects, "assign")
      .mockResolvedValue({ project_id: "proj-beta" });

    renderWithProviders(
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="horizontal"
        singleRow
      />,
    );

    const alphaPill = await screen.findByTestId("tab-group-pill-proj-alpha");
    const betaPill = screen.getByTestId("tab-group-pill-proj-beta");
    expect(alphaPill).toBeVisible();
    expect(betaPill).toBeVisible();

    // Project overview link is accessible right on the pill.
    expect(
      within(alphaPill).getByRole("link", { name: "Open project Alpha UI" }),
    ).toHaveAttribute("href", "/projects/private/host-a/proj-alpha");

    // Expanded horizontal groups render a continuous top bar over their tabs instead of per-tab bottom borders.
    const betaGroupItems = screen.getByTestId("tab-group-items-proj-beta");
    expect(betaGroupItems).toHaveClass("border-t-2", "border-emerald-400/60");
    const betaTabWrapper = within(betaGroupItems)
      .getByRole("tab", { name: /RisingWave check/i })
      .closest("[draggable]") as HTMLElement;
    expect(betaTabWrapper).not.toHaveClass("border-b-2");

    // Clicking the pill collapses its horizontal tabs and shows the count.
    await userEvent.click(
      within(betaPill).getByRole("button", {
        name: "Collapse Beta Rollout group",
      }),
    );
    expect(screen.queryByTestId("tab-group-items-proj-beta")).toBeNull();
    expect(screen.queryByRole("tab", { name: /RisingWave check/i })).toBeNull();
    expect(betaPill).toHaveTextContent("2");

    // Dropping an ungrouped tab onto the horizontal pill assigns it to that project.
    const ungroupedTab = screen
      .getByRole("tab", { name: /Ad-hoc notes/i })
      .closest("[draggable]") as HTMLElement;
    const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
    fireEvent.dragStart(ungroupedTab, { dataTransfer });
    fireEvent.dragOver(betaPill);
    fireEvent.drop(betaPill);
    fireEvent.dragEnd(ungroupedTab);

    await waitFor(() =>
      expect(assignSpy).toHaveBeenCalledWith(
        "host-a",
        "s-ungrouped",
        "proj-beta",
      ),
    );
  });

  it("keeps tablist keyboard-reachable when the active tab is in a collapsed group and navigates horizontal ungrouped tabs even if __ungrouped__ was collapsed vertically", async () => {
    vi.spyOn(privateProjects, "list").mockResolvedValue(sampleProjects);
    localStorage.setItem(
      TAB_GROUPS_COLLAPSED_KEY,
      JSON.stringify(["host-a:proj-alpha", "__ungrouped__"]),
    );

    renderWithProviders(
      <PrivateSessionTabs
        sessions={groupedSessions}
        hostId="host-a"
        currentId="s-alpha-1"
        orientation="horizontal"
        singleRow
      />,
    );

    await screen.findByTestId("tab-group-pill-proj-alpha");
    const firstVisibleTab = screen.getByRole("tab", {
      name: /RisingWave check/i,
    });
    // Active tab (s-alpha-1) is hidden in collapsed Alpha UI, so first visible tab gets tabIndex 0.
    expect(firstVisibleTab).toHaveAttribute("tabindex", "0");

    // ArrowRight moves through Beta Rollout tabs AND reaches visible Ungrouped tab ("Ad-hoc notes").
    firstVisibleTab.focus();
    fireEvent.keyDown(firstVisibleTab, { key: "ArrowRight" });
    const secondVisible = screen.getByRole("tab", { name: /ArgoCD rollout/i });
    expect(document.activeElement).toBe(secondVisible);
    fireEvent.keyDown(secondVisible, { key: "ArrowRight" });
    const ungroupedVisible = screen.getByRole("tab", {
      name: /Ad-hoc notes/i,
    });
    expect(document.activeElement).toBe(ungroupedVisible);
  });

  it("does not commit an accidental reorder when a drag with preview is dropped on a blocked cross-host header", async () => {
    vi.spyOn(privateProjects, "list").mockImplementation(async (hostId) =>
      hostId === "host-a" ? [sampleProjects[0]] : [sampleProjects[1]],
    );
    const assignSpy = vi
      .spyOn(privateProjects, "assign")
      .mockResolvedValue({ project_id: "proj-alpha" });

    renderWithProviders(
      <PrivateSessionTabs
        sessions={[groupedSessions[1], groupedSessions[3]]}
        hostId="host-a"
        hostLabel="MacBook"
        currentId="s-beta-1"
        otherHosts={[
          {
            hostId: "host-b",
            label: "Coder",
            sessions: [groupedSessions[2]],
          },
        ]}
        orientation="vertical"
        side="right"
      />,
    );

    await screen.findByTestId("tab-group-proj-alpha");
    await screen.findByTestId("tab-group-proj-beta");

    const beta1 = screen
      .getByRole("tab", { name: /RisingWave check/i })
      .closest("[draggable]") as HTMLElement;
    const beta2 = screen
      .getByRole("tab", { name: /ArgoCD rollout/i })
      .closest("[draggable]") as HTMLElement;
    const hostBHeader = within(
      screen.getByTestId("tab-group-proj-alpha"),
    ).getByRole("button", { name: "Collapse Alpha UI group" })
      .parentElement as HTMLElement;

    vi.spyOn(beta2, "getBoundingClientRect").mockReturnValue({
      top: 100,
      bottom: 140,
      height: 40,
      left: 0,
      right: 200,
      width: 200,
      x: 0,
      y: 100,
      toJSON: () => ({}),
    });

    const dataTransfer = { setData: vi.fn(), effectAllowed: "" };
    // Start dragging beta1 over beta2 (creates reorder preview), then drop on blocked host-b header.
    fireEvent.dragStart(beta1, { dataTransfer });
    fireEvent.dragOver(beta2, { clientX: 50, clientY: 135 });
    fireEvent.dragOver(hostBHeader);
    fireEvent.drop(hostBHeader);
    fireEvent.dragEnd(beta1);

    expect(assignSpy).not.toHaveBeenCalled();
    const tabTitles = screen
      .getAllByRole("tab")
      .map((el) => el.title.split("\n")[0]);
    expect(tabTitles).toEqual([
      "Tab groups layout",
      "RisingWave check",
      "ArgoCD rollout",
    ]);
  });

  it("does not call privateProjects.list when no running session belongs to a project", () => {
    const listSpy = vi
      .spyOn(privateProjects, "list")
      .mockResolvedValue(sampleProjects);

    renderWithProviders(
      <PrivateSessionTabs
        sessions={[groupedSessions[0]]}
        hostId="host-a"
        currentId="s-ungrouped"
        orientation="vertical"
        side="right"
      />,
    );

    expect(screen.getByTestId("tab-group-todo")).toBeVisible();
    expect(listSpy).not.toHaveBeenCalled();
  });
});
