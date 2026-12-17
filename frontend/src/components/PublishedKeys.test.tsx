import { beforeEach, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { PublishedKeys } from "./PublishedKeys";
import { ApiError } from "@/lib/api";

const api = vi.hoisted(() => ({
  userKeyDirectory: vi.fn(),
  removePublishedKey: vi.fn(),
}));
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  api,
}));
vi.mock("@/lib/useAuth", () => ({
  useAuth: () => ({ user: { email: "alice@example.com" } }),
}));

const old = {
  kid: "A".repeat(43),
  alg: "ed25519" as const,
  public_key: "public",
  label: "Mac (agent)",
  created_at: "2026-12-12T10:00:00Z",
  linked: false,
};
const current = {
  ...old,
  kid: "C".repeat(43),
  created_at: "2026-12-17T10:00:00Z",
  linked: true,
};
const directory = (keys: (typeof old)[]) => [
  { email: "alice@example.com", display_name: "Alice", keys },
  {
    email: "alice@example.com.au",
    display_name: "Other Alice",
    keys: [{ ...old, kid: "B".repeat(43), label: "Not mine" }],
  },
];

beforeEach(() => {
  vi.clearAllMocks();
  api.userKeyDirectory.mockResolvedValue(directory([old, current]));
});

it("shows only your own keys, with which one is current and when each was published", async () => {
  renderWithProviders(<PublishedKeys />);
  expect(
    await screen.findByText(
      "Not linked to a machine. It may be an old key · published 2026-12-12",
    ),
  ).toBeInTheDocument();
  expect(
    screen.getByText("Current key of its machine · published 2026-12-17"),
  ).toBeInTheDocument();
  expect(api.userKeyDirectory).toHaveBeenCalledWith("alice@example.com", 50);
  expect(screen.queryByText("Not mine")).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: /^Remove / })).toHaveLength(2);
});

it("removes a key only after confirming, then shows the list without it", async () => {
  const confirm = vi.spyOn(window, "confirm");
  renderWithProviders(<PublishedKeys />);
  const button = await screen.findByRole("button", {
    name: `Remove Mac (agent) (${old.kid})`,
  });
  confirm.mockReturnValueOnce(false);
  await userEvent.click(button);
  expect(api.removePublishedKey).not.toHaveBeenCalled();
  expect(confirm).toHaveBeenCalledWith(
    expect.stringContaining("fingerprint AAAAAAAA…, published 2026-12-12"),
  );

  api.removePublishedKey.mockResolvedValue(undefined);
  api.userKeyDirectory.mockResolvedValue(directory([current]));
  confirm.mockReturnValueOnce(true);
  await userEvent.click(button);
  await waitFor(() =>
    expect(api.removePublishedKey).toHaveBeenCalledWith(old.kid),
  );
  expect(await screen.findByText(/Key removed/)).toBeInTheDocument();
  await waitFor(() =>
    expect(
      screen.queryByRole("button", { name: `Remove Mac (agent) (${old.kid})` }),
    ).not.toBeInTheDocument(),
  );
  confirm.mockRestore();
});

it.each([
  [new ApiError(404, "not found"), "That key was already removed."],
  [new ApiError(401, "not authenticated"), "Sign in again to remove keys."],
  [new ApiError(500, "database unavailable"), "Could not remove the key: database unavailable"],
  [
    new TypeError("Failed to fetch"),
    "Could not confirm the key was removed. Check your connection and try again.",
  ],
])("explains a failed removal: %s", async (error, text) => {
  vi.spyOn(window, "confirm").mockReturnValue(true);
  api.removePublishedKey.mockRejectedValue(error);
  renderWithProviders(<PublishedKeys />);
  await userEvent.click(
    await screen.findByRole("button", {
      name: `Remove Mac (agent) (${old.kid})`,
    }),
  );
  expect(await screen.findByText(text)).toBeInTheDocument();
  vi.restoreAllMocks();
});

it("finds your own keys whatever the case of your email", async () => {
  api.userKeyDirectory.mockResolvedValue([
    { email: "Alice@Example.com", display_name: "Alice", keys: [current] },
  ]);
  renderWithProviders(<PublishedKeys />);
  expect(
    await screen.findByText("Current key of its machine · published 2026-12-17"),
  ).toBeInTheDocument();
});
