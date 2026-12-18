import { beforeEach, expect, it, vi } from "vitest";
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { SessionShareDialog } from "./SessionShareDialog";
import { LOCAL_HOST_ID, localRequest } from "@/lib/localHost";
import { hostControl } from "@/lib/hostControl";
import { makeTestHost } from "@/lib/testHost";
import { shareCode } from "@/lib/pairCode";
import { buildSharedLink } from "@/routes/SharedSession";

vi.mock("@/lib/localHost", () => ({
  LOCAL_HOST_ID: "local",
  localRequest: vi.fn(),
  useLocalHost: () => ({ local: true, authenticated: true, error: null }),
}));
vi.mock("@/lib/hostControl", async (original) => ({
  ...(await original<typeof import("@/lib/hostControl")>()),
  hostControl: {
    publicationStatus: vi.fn(),
    listAccess: vi.fn(),
    trustPublishedBrowser: vi.fn(),
    addGrant: vi.fn(),
    removeGrant: vi.fn(),
  },
}));
vi.mock("@/lib/api", () => ({
  api: {
    searchUsers: vi.fn().mockResolvedValue([]),
    userKeyDirectory: vi.fn().mockResolvedValue([]),
  },
}));

const SESSION = "11111111-2222-4333-8444-555555555555";
const COLLEAGUE_KEY = {
  kid: "K".repeat(43),
  alg: "es256" as const,
  public_key: "B".repeat(88),
  label: "Chrome on macOS",
  created_at: "2026-12-10T10:00:00Z",
};

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
});

it("derives the 6-word safety code from local /api/status, trusts locally as agent, and builds the hosted share link", async () => {
  const owner = await makeTestHost();
  let resolveStatus!: (status: { descriptor: string; server: string }) => void;
  vi.mocked(localRequest).mockImplementation((path: string) => {
    if (path === "/api/status") {
      return new Promise((resolve) => {
        resolveStatus = resolve;
      });
    }
    if (path.startsWith("/api/users?")) {
      return Promise.resolve({
        users: [
          {
            email: "sjuul@arrakis.tech",
            display_name: "Sjuul",
            keys: [COLLEAGUE_KEY],
          },
        ],
      });
    }
    throw new Error(`Unexpected local endpoint: ${path}`);
  });
  vi.mocked(hostControl.publicationStatus).mockResolvedValue({
    state: "private",
    rev: 0,
    audience: null,
    published: 0,
    pending: 0,
    error: null,
  });
  vi.mocked(hostControl.listAccess).mockResolvedValue([]);
  vi.mocked(hostControl.trustPublishedBrowser).mockResolvedValue({
    kid: COLLEAGUE_KEY.kid,
  });

  const user = userEvent.setup();
  renderWithProviders(
    <SessionShareDialog
      hostId={LOCAL_HOST_ID}
      sessionId={SESSION}
      title="Work"
      open
      onOpenChange={() => {}}
    />,
  );

  await user.type(
    screen.getByLabelText("Add teammate"),
    "sjuul@arrakis.tech",
  );
  await user.click(await screen.findByText("sjuul@arrakis.tech"));

  expect(await screen.findByText("Loading safety code…")).toBeInTheDocument();
  expect(
    screen.getByRole("checkbox", {
      name: "Confirm safety code for sjuul@arrakis.tech",
    }),
  ).toBeDisabled();
  expect(screen.getByRole("button", { name: "Verify and share" })).toBeDisabled();

  await act(async () =>
    resolveStatus({
      descriptor: owner.descriptor,
      server: "https://conversations.arrakis.dev",
    }),
  );

  const expected = await shareCode(owner.key, COLLEAGUE_KEY.public_key);
  expect(
    await screen.findByTestId(`share-code-${COLLEAGUE_KEY.kid}`),
  ).toHaveTextContent(expected);
  expect(localRequest).toHaveBeenCalledWith("/api/status");

  await user.click(
    screen.getByRole("checkbox", {
      name: "Confirm safety code for sjuul@arrakis.tech",
    }),
  );
  await user.click(screen.getByRole("button", { name: "Verify and share" }));

  await waitFor(() =>
    expect(hostControl.trustPublishedBrowser).toHaveBeenCalledWith(
      LOCAL_HOST_ID,
      {
        kid: COLLEAGUE_KEY.kid,
        public_key: COLLEAGUE_KEY.public_key,
        label: "sjuul@arrakis.tech",
        kind: "agent",
        compared: true,
        grants: [`history.read:${SESSION}`, "ceiling:session.write"],
      },
    ),
  );
  expect(await screen.findByRole("status")).toHaveTextContent(
    /Trusted sjuul@arrakis\.tech/i,
  );

  await user.click(screen.getByRole("button", { name: "Copy share link" }));
  expect(await screen.findByRole("status")).toHaveTextContent(
    /Share link copied/i,
  );
  expect(await navigator.clipboard.readText()).toBe(
    buildSharedLink(
      "https://conversations.arrakis.dev",
      SESSION,
      owner.descriptor,
      { title: "Work" },
    ),
  );
});

it("withholds Copy share link on local host when /api/status has no non-loopback server URL", async () => {
  const owner = await makeTestHost();
  vi.mocked(localRequest).mockImplementation((path: string) => {
    if (path === "/api/status") {
      return Promise.resolve({
        descriptor: owner.descriptor,
        server: "http://127.0.0.1:8088",
      });
    }
    return Promise.resolve({ users: [] });
  });
  vi.mocked(hostControl.publicationStatus).mockResolvedValue({
    state: "private",
    rev: 0,
    audience: null,
    published: 0,
    pending: 0,
    error: null,
  });
  vi.mocked(hostControl.listAccess).mockResolvedValue([]);

  renderWithProviders(
    <SessionShareDialog
      hostId={LOCAL_HOST_ID}
      sessionId={SESSION}
      title="Work"
      open
      onOpenChange={() => {}}
    />,
  );

  expect(
    await screen.findByText(/Connect this host to a hosted Conversations server/i),
  ).toBeInTheDocument();
  expect(
    screen.queryByRole("button", { name: "Copy share link" }),
  ).toBeNull();
});
