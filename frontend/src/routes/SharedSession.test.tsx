import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import { Route, Routes } from "react-router-dom";
import { renderWithProviders } from "@/test/utils";
import { buildSharedLink, parseSharedLink, SharedSession } from "./SharedSession";
import { activeHost, pairHost, unpairHost } from "@/lib/hostPairing";
import { sharedHost } from "@/lib/sharedHosts";
import { makeTestHost } from "@/lib/testHost";
import { HostControlError } from "@/lib/hostControl";
import { useLocalHost } from "@/lib/localHost";
import { useBrowserPublication } from "@/lib/browserPublication";
import { useAuth } from "@/lib/useAuth";

const control = vi.hoisted(() => ({
  privateRead: vi.fn(),
}));
const authMocks = vi.hoisted(() => ({
  loadBrowserKey: vi.fn(),
}));
const apiMocks = vi.hoisted(() => ({
  getSession: vi.fn(),
}));

vi.mock("@/lib/hostControl", async (original) => ({
  ...(await original<typeof import("@/lib/hostControl")>()),
  hostControl: control,
}));
vi.mock("@/lib/hostAuth", async (original) => ({
  ...(await original<typeof import("@/lib/hostAuth")>()),
  loadBrowserKey: authMocks.loadBrowserKey,
}));
vi.mock("@/lib/api", () => ({ api: apiMocks }));
vi.mock("@/lib/localHost", () => ({ useLocalHost: vi.fn() }));
vi.mock("@/lib/useAuth", () => ({ useAuth: vi.fn() }));
vi.mock("@/lib/browserPublication", () => ({
  useBrowserPublication: vi.fn(),
}));

describe("SharedSession", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    vi.mocked(useLocalHost).mockReturnValue({
      local: false,
      authenticated: false,
      error: null,
    });
    vi.mocked(useAuth).mockReturnValue({
      user: {
        email: "robert@arrakis.tech",
        display_name: "Robert",
        is_admin: false,
      },
      authEnabled: true,
      isLoading: false,
    } as ReturnType<typeof useAuth>);
    vi.mocked(useBrowserPublication).mockReturnValue({
      key: {
        data: {
          kid: "browser-kid-1",
          publicRaw: new Uint8Array([1, 2, 3, 4]),
        },
      },
      registration: { data: true },
      publish: { mutate: vi.fn(), isPending: false, isSuccess: false, error: null },
    } as unknown as ReturnType<typeof useBrowserPublication>);
    authMocks.loadBrowserKey.mockResolvedValue({
      kid: "browser-kid-1",
      publicRaw: new Uint8Array([1, 2, 3, 4]),
    });
    apiMocks.getSession.mockRejectedValue(new Error("not found"));
  });

  it("round-trips host descriptor and metadata through the hash fragment", async () => {
    const colleague = await makeTestHost();
    const href = buildSharedLink(
      "https://conversations.arrakis.dev",
      "sess-1",
      colleague.descriptor,
      { from: "sjuul@arrakis.tech", title: "Debug rollout" },
    );
    const url = new URL(href);
    expect(url.pathname).toBe("/shared/sess-1");
    const parsed = await parseSharedLink(url.hash);
    expect(parsed).toEqual({
      host: { id: colleague.id, key: colleague.key },
      descriptor: colleague.descriptor,
      from: "sjuul@arrakis.tech",
      title: "Debug rollout",
    });
  });

  it("saves the colleague host in sharedHosts without changing activeHost and shows one 6-word safety code while waiting", async () => {
    const own = await makeTestHost();
    const colleague = await makeTestHost();
    await pairHost(own.descriptor, "Robert's Mac");
    control.privateRead.mockRejectedValue(
      new HostControlError("Not approved", "refused"),
    );

    const href = buildSharedLink(
      "https://conversations.arrakis.dev",
      "sess-1",
      colleague.descriptor,
      { from: "sjuul@arrakis.tech", title: "Debug rollout" },
    );
    const url = new URL(href);
    renderWithProviders(
      <Routes>
        <Route path="/shared/:id" element={<SharedSession />} />
      </Routes>,
      { route: url.pathname + url.hash },
    );

    const waiting = await screen.findByTestId("shared-waiting-approval");
    expect(waiting).toHaveTextContent("sjuul@arrakis.tech");
    const code = await screen.findByTestId("share-code");
    expect(code.textContent?.trim().split(" ")).toHaveLength(6);

    // Colleague's host is stored separately; personal active host is untouched.
    expect(sharedHost(colleague.id)?.ownerEmail).toBe("sjuul@arrakis.tech");
    expect(activeHost()?.id).toBe(own.id);
    unpairHost(own.id);
  });

  it("redirects straight into the private session once the host grants access", async () => {
    const colleague = await makeTestHost();
    control.privateRead.mockResolvedValue([
      {
        id: "sess-1",
        agent: "claude",
        cwd: "/work",
        title: "Debug rollout",
        messages: 2,
        last_activity: "2026-12-11T12:00:00Z",
        running: true,
      },
    ]);

    const href = buildSharedLink(
      "https://conversations.arrakis.dev",
      "sess-1",
      colleague.descriptor,
      { from: "sjuul@arrakis.tech" },
    );
    const url = new URL(href);
    renderWithProviders(
      <Routes>
        <Route path="/shared/:id" element={<SharedSession />} />
        <Route
          path="/private/:id"
          element={<div data-testid="opened-private">Private view</div>}
        />
      </Routes>,
      { route: url.pathname + url.hash },
    );

    await waitFor(() =>
      expect(screen.getByTestId("opened-private")).toBeVisible(),
    );
  });
});
