import { beforeEach, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { CliPassword } from "./CliPassword";
import { ApiError } from "@/lib/api";
import { AUTH_QUERY_KEY } from "@/lib/useAuth";

const api = vi.hoisted(() => ({
  authConfig: vi.fn(),
  setPassword: vi.fn(),
}));
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  api,
}));

function signedIn(flags: {
  google_enabled: boolean;
  password_enabled: boolean;
  can_set_password: boolean;
}) {
  api.authConfig.mockResolvedValue({
    google_enabled: flags.google_enabled,
    password_enabled: flags.password_enabled,
    registration_enabled: false,
    user: {
      email: "dev@example.com",
      display_name: "Dev",
      can_set_password: flags.can_set_password,
    },
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  signedIn({
    google_enabled: true,
    password_enabled: true,
    can_set_password: true,
  });
  api.setPassword.mockResolvedValue({ ok: true });
});

it("sets the password from a Google session and says what it signs out", async () => {
  const user = userEvent.setup();
  renderWithProviders(<CliPassword />);

  expect(
    await screen.findByRole("heading", { name: "CLI password" }),
  ).toBeVisible();
  expect(
    screen.getByText(/signs in with dev@example\.com and this password/),
  ).toHaveTextContent(
    "Setting it signs out your other browser sessions and CLI logins.",
  );
  await user.type(screen.getByLabelText("New password"), "new-password");
  await user.type(screen.getByLabelText("Confirm new password"), "new-password");
  await user.click(screen.getByRole("button", { name: "Set password" }));

  await waitFor(() =>
    expect(api.setPassword).toHaveBeenCalledWith("new-password"),
  );
  expect(await screen.findByRole("status")).toHaveTextContent("Password set.");
  expect(screen.getByLabelText("New password")).toHaveValue("");
});

it("does not submit when the password confirmation differs", async () => {
  const user = userEvent.setup();
  renderWithProviders(<CliPassword />);

  await user.type(await screen.findByLabelText("New password"), "new-password");
  await user.type(
    screen.getByLabelText("Confirm new password"),
    "other-password",
  );
  await user.click(screen.getByRole("button", { name: "Set password" }));

  expect(screen.getByRole("alert")).toHaveTextContent("Passwords do not match.");
  expect(api.setPassword).not.toHaveBeenCalled();
});

it("shows the server's refusal and reads the session again", async () => {
  api.setPassword.mockRejectedValue(
    new ApiError(403, "sign in with Google to set or change your password"),
  );
  const user = userEvent.setup();
  renderWithProviders(<CliPassword />);

  await user.type(await screen.findByLabelText("New password"), "new-password");
  await user.type(screen.getByLabelText("Confirm new password"), "new-password");
  await user.click(screen.getByRole("button", { name: "Set password" }));

  expect(await screen.findByRole("alert")).toHaveTextContent(
    "sign in with Google to set or change your password",
  );
  await waitFor(() => expect(api.authConfig).toHaveBeenCalledTimes(2));
});

it("asks a password session to sign in with Google instead of showing the form", async () => {
  signedIn({
    google_enabled: true,
    password_enabled: true,
    can_set_password: false,
  });
  renderWithProviders(<CliPassword />);

  expect(
    await screen.findByText(
      "To set or change the password, sign out and sign in again with Google.",
    ),
  ).toBeVisible();
  expect(screen.queryByLabelText("New password")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Set password" })).toBeNull();
});

it.each([
  { google_enabled: false, password_enabled: true },
  { google_enabled: true, password_enabled: false },
])(
  "renders nothing with Google $google_enabled and passwords $password_enabled",
  async (flags) => {
    signedIn({ ...flags, can_set_password: false });
    const { queryClient } = renderWithProviders(<CliPassword />);

    await waitFor(() =>
      expect(queryClient.getQueryData(AUTH_QUERY_KEY)).toBeTruthy(),
    );
    expect(screen.queryByRole("heading")).toBeNull();
    expect(screen.queryByText(/password/i)).toBeNull();
  },
);
