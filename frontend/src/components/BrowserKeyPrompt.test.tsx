import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { BrowserKeyPrompt, defaultBrowserLabel } from "./BrowserKeyPrompt";
import { useAuth } from "@/lib/useAuth";
import { useLocalHost } from "@/lib/localHost";
import { useBrowserPublication } from "@/lib/browserPublication";

vi.mock("@/lib/useAuth", () => ({ useAuth: vi.fn() }));
vi.mock("@/lib/localHost", () => ({ useLocalHost: vi.fn() }));
vi.mock("@/lib/browserPublication", () => ({
  useBrowserPublication: vi.fn(),
}));

describe("defaultBrowserLabel", () => {
  it("builds a readable browser and OS label", () => {
    expect(
      defaultBrowserLabel(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
      ),
    ).toBe("Chrome on macOS");
    expect(
      defaultBrowserLabel(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1",
      ),
    ).toBe("Safari on iOS");
    expect(defaultBrowserLabel("")).toBe("This browser");
  });
});

describe("BrowserKeyPrompt", () => {
  const mutate = vi.fn();

  beforeEach(async () => {
    localStorage.clear();
    vi.clearAllMocks();
    const { pairHost } = await import("@/lib/hostPairing");
    const { makeTestHost } = await import("@/lib/testHost");
    const own = await makeTestHost();
    await pairHost(own.descriptor, "Work Mac");
    vi.mocked(useAuth).mockReturnValue({
      user: {
        email: "robert@arrakis.tech",
        display_name: "Robert",
        is_admin: false,
      },
      authEnabled: true,
      isLoading: false,
    } as ReturnType<typeof useAuth>);
    vi.mocked(useLocalHost).mockReturnValue({
      local: false,
      authenticated: false,
      error: null,
    });
    vi.mocked(useBrowserPublication).mockReturnValue({
      key: { data: { kid: "browser-kid-1" } },
      registration: { data: false },
      publish: { mutate, isPending: false, isSuccess: false, error: null },
    } as unknown as ReturnType<typeof useBrowserPublication>);
  });

  it("prompts signed-in users once and publishes with the chosen label", async () => {
    const user = userEvent.setup();
    renderWithProviders(<BrowserKeyPrompt />, { route: "/" });
    expect(screen.getByTestId("browser-key-prompt")).toBeVisible();
    const input = screen.getByLabelText("Browser name");
    await user.clear(input);
    await user.type(input, "Work Chrome");
    await user.click(
      screen.getByRole("button", { name: "Publish browser key" }),
    );
    expect(mutate).toHaveBeenCalledWith(
      "Work Chrome",
      expect.objectContaining({ onSuccess: expect.any(Function) }),
    );
  });

  it("remembers dismissal per browser key", async () => {
    const user = userEvent.setup();
    renderWithProviders(<BrowserKeyPrompt />, { route: "/" });
    await user.click(screen.getByRole("button", { name: "Not now" }));
    expect(screen.queryByTestId("browser-key-prompt")).toBeNull();
    expect(
      localStorage.getItem("conversations.browser-key-prompt-dismissed"),
    ).toBe("robert@arrakis.tech:browser-kid-1");
  });

  it("suppresses the shell banner on /settings, /shared/*, and active session routes", () => {
    for (const route of [
      "/settings",
      "/shared/sess-1",
      "/private/sess-1",
      "/sessions/sess-1",
      "/live/sess-1",
    ]) {
      const { unmount } = renderWithProviders(<BrowserKeyPrompt />, { route });
      expect(screen.queryByTestId("browser-key-prompt")).toBeNull();
      unmount();
    }
  });
});
