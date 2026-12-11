import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router-dom";
import { renderWithProviders } from "@/test/utils";
import { buildSharedLink, parseSharedLink, SharedSession } from "./SharedSession";
import { activeHost, pairHost, unpairHost } from "@/lib/hostPairing";
import { saveSharedHost, sharedHost } from "@/lib/sharedHosts";
import { makeTestHost } from "@/lib/testHost";
import { HostControlError } from "@/lib/hostControl";
import { useLocalHost } from "@/lib/localHost";
import { useBrowserPublication } from "@/lib/browserPublication";
import { useAuth } from "@/lib/useAuth";

const control = vi.hoisted(() => ({
  privateRead: vi.fn(),
}));
const unlockAgainMock = vi.hoisted(() => vi.fn());
const apiMocks = vi.hoisted(() => ({
  getSession: vi.fn(),
}));

vi.mock("@/lib/hostControl", async (original) => ({
  ...(await original<typeof import("@/lib/hostControl")>()),
  hostControl: control,
  unlockAgain: unlockAgainMock,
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

  it("asks confirmation before saving an unknown host, leaves activeHost untouched, and shows one 6-word safety code while waiting", async () => {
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
    const user = userEvent.setup();
    renderWithProviders(
      <Routes>
        <Route path="/shared/:id" element={<SharedSession />} />
      </Routes>,
      { route: url.pathname + url.hash },
    );

    // Must not persist or probe an untrusted descriptor before user clicks Connect.
    expect(await screen.findByTestId("shared-host-confirm")).toBeVisible();
    expect(sharedHost(colleague.id)).toBeNull();
    expect(control.privateRead).not.toHaveBeenCalled();

    await user.click(
      screen.getByRole("button", { name: "Connect to shared session" }),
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

  it("connects immediately for an already-saved shared host and opens the session when granted", async () => {
    const colleague = await makeTestHost();
    await saveSharedHost(colleague.descriptor, {
      ownerEmail: "sjuul@arrakis.tech",
    });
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

  it("shows offline status and offline server copy link when privateRead fails with transport 503/offline", async () => {
    const colleague = await makeTestHost();
    await saveSharedHost(colleague.descriptor, {
      ownerEmail: "sjuul@arrakis.tech",
    });
    control.privateRead.mockRejectedValue(
      new HostControlError("Your host is unavailable (503).", "transport"),
    );
    apiMocks.getSession.mockResolvedValue({ id: "sess-1", title: "Debug rollout" });

    renderWithProviders(
      <Routes>
        <Route path="/shared/:id" element={<SharedSession />} />
      </Routes>,
      { route: `/shared/sess-1?host=${colleague.id}` },
    );

    expect(await screen.findByTestId("shared-host-offline")).toBeVisible();
    expect(
      await screen.findByRole("link", { name: "Read offline copy" }),
    ).toHaveAttribute("href", "/sessions/sess-1");
  });

  it("surfaces untrusted signature errors as an alert instead of waiting for approval", async () => {
    const colleague = await makeTestHost();
    await saveSharedHost(colleague.descriptor, {
      ownerEmail: "sjuul@arrakis.tech",
    });
    control.privateRead.mockRejectedValue(
      new HostControlError("Bad signature from relay", "untrusted"),
    );

    renderWithProviders(
      <Routes>
        <Route path="/shared/:id" element={<SharedSession />} />
      </Routes>,
      { route: `/shared/sess-1?host=${colleague.id}` },
    );

    expect(await screen.findByTestId("shared-host-untrusted")).toBeVisible();
    expect(screen.queryByTestId("shared-waiting-approval")).toBeNull();
  });

  it("offers passkey unlock when a passkey-mode shared host delegation has expired", async () => {
    const colleague = await makeTestHost();
    await saveSharedHost(colleague.descriptor, {
      ownerEmail: "sjuul@arrakis.tech",
      authMode: "passkey",
    });
    control.privateRead.mockRejectedValueOnce(
      new HostControlError("Unlock this device with your passkey", "locked"),
    );
    control.privateRead.mockResolvedValueOnce([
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
    unlockAgainMock.mockResolvedValue(undefined);

    const user = userEvent.setup();
    renderWithProviders(
      <Routes>
        <Route path="/shared/:id" element={<SharedSession />} />
        <Route
          path="/private/:id"
          element={<div data-testid="opened-private">Private view</div>}
        />
      </Routes>,
      { route: `/shared/sess-1?host=${colleague.id}` },
    );

    expect(await screen.findByTestId("shared-host-locked")).toBeVisible();
    await user.click(
      screen.getByRole("button", { name: "Unlock with passkey" }),
    );
    expect(unlockAgainMock).toHaveBeenCalledWith(colleague.id);
    await waitFor(() =>
      expect(screen.getByTestId("opened-private")).toBeVisible(),
    );
  });
});
