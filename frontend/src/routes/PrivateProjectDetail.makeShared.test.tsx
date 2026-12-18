import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router-dom";
import { renderWithProviders } from "@/test/utils";
import { ApiError } from "@/lib/api";
import { PrivateProjectDetail } from "./PrivateProjectDetail";
import type { Project } from "@/lib/types";

const project: Project = {
  id: "3f2b8c1e-5a47-4d0e-9b6a-1c2d3e4f5a6b",
  name: "SCIM",
  description: "Provisioning work",
  color: "emerald",
  owner_email: null,
  session_count: 0,
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-10T00:00:00Z",
};

let mockPaired: Array<{ id: string; label: string; key?: string }> = [];

vi.mock("@/lib/hostPairing", async () => {
  const actual =
    await vi.importActual<typeof import("@/lib/hostPairing")>(
      "@/lib/hostPairing",
    );
  return {
    ...actual,
    usePairedHosts: () => ({ hosts: mockPaired, active: null }),
  };
});

vi.mock("@/lib/useAuth", () => ({
  useAuth: () => ({
    user: { email: "alice@example.com", display_name: null },
  }),
}));

vi.mock("@/lib/api", async () => {
  const actual = await vi.importActual<typeof import("@/lib/api")>("@/lib/api");
  return {
    ...actual,
    api: {
      ...actual.api,
      projects: vi.fn(),
      getProject: vi.fn(),
      createSharedProject: vi.fn(),
    },
  };
});

vi.mock("@/lib/privateProjects", () => ({
  privateProjects: {
    list: vi.fn(),
    create: vi.fn(),
    shareClaim: vi.fn(),
    update: vi.fn(),
    delete: vi.fn(),
    assign: vi.fn(),
  },
}));

vi.mock("@/routes/PrivateSessions", () => ({
  useHostSessions: () => ({
    data: [],
    isLoading: false,
    archiveLoading: false,
    isError: false,
    error: null,
    refetch: vi.fn(),
  }),
}));

vi.mock("@/components/HostActions", () => ({
  defaultSettingsQuery: () => ({
    queryKey: ["user-settings"],
    queryFn: async () => ({ default_agent: "opencode" }),
  }),
  waitForLive: vi.fn(),
}));

import { api } from "@/lib/api";
import { privateProjects } from "@/lib/privateProjects";

const HOST = { id: "host-laptop", label: "MacBook", key: "KEY" };
const CLAIM = { host_key: "KEY", op: "OP", sig: "SIG" };

beforeEach(() => {
  vi.clearAllMocks();
  mockPaired = [HOST];
  vi.mocked(privateProjects.list).mockResolvedValue([project]);
  vi.mocked(privateProjects.shareClaim).mockResolvedValue(CLAIM);
  vi.mocked(api.projects).mockResolvedValue([]);
  vi.mocked(api.createSharedProject).mockResolvedValue(project);
});

function renderDetail() {
  return renderWithProviders(
    <Routes>
      <Route
        path="/projects/private/:hostId/:projectId"
        element={<PrivateProjectDetail />}
      />
      <Route path="/projects/:id" element={<div>Shared project page</div>} />
    </Routes>,
    { route: `/projects/private/host-laptop/${project.id}` },
  );
}

async function confirmMakeShared(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole("button", { name: "Make shared" }));
  const dialog = await screen.findByRole("dialog");
  await user.click(within(dialog).getByRole("button", { name: "Make shared" }));
}

describe("PrivateProjectDetail make shared", () => {
  it("hides the action when the host is not one of the user's own machines", async () => {
    mockPaired = [];
    renderDetail();
    expect(await screen.findByText("SCIM")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Make shared" }),
    ).not.toBeInTheDocument();
    expect(api.projects).not.toHaveBeenCalled();
  });

  it("explains what is stored, using the machine's label", async () => {
    const user = userEvent.setup();
    renderDetail();
    await user.click(
      await screen.findByRole("button", { name: "Make shared" }),
    );
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByText(/Your sessions stay on MacBook\./),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText(/which machines are linked/),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByText(/already given access to this project keep it/),
    ).toBeInTheDocument();
  });

  it("asks the host for a claim, creates the shared project with it, and navigates", async () => {
    const user = userEvent.setup();
    renderDetail();
    await confirmMakeShared(user);

    expect(await screen.findByText("Shared project page")).toBeInTheDocument();
    expect(privateProjects.shareClaim).toHaveBeenCalledWith(
      "host-laptop",
      project.id,
      "alice@example.com",
    );
    expect(api.createSharedProject).toHaveBeenCalledWith(
      "SCIM",
      "Provisioning work",
      "emerald",
      CLAIM,
      "MacBook",
    );
    expect(
      vi.mocked(privateProjects.shareClaim).mock.invocationCallOrder[0],
    ).toBeLessThan(vi.mocked(api.createSharedProject).mock.invocationCallOrder[0]);
    expect(
      await screen.findByText(
        "SCIM is now shared. Add members to invite teammates.",
      ),
    ).toBeInTheDocument();
  });

  it("is safe against a double click", async () => {
    const user = userEvent.setup();
    let release!: (p: Project) => void;
    vi.mocked(api.createSharedProject).mockReturnValue(
      new Promise<Project>((resolve) => {
        release = resolve;
      }),
    );
    renderDetail();
    await user.click(
      await screen.findByRole("button", { name: "Make shared" }),
    );
    const dialog = await screen.findByRole("dialog");
    await user.click(
      within(dialog).getByRole("button", { name: "Make shared" }),
    );
    const busy = within(dialog).getByRole("button", { name: "Sharing…" });
    expect(busy).toBeDisabled();
    await user.click(busy);
    expect(privateProjects.shareClaim).toHaveBeenCalledTimes(1);
    release(project);
    expect(await screen.findByText("Shared project page")).toBeInTheDocument();
    expect(api.createSharedProject).toHaveBeenCalledTimes(1);
  });

  it("tells the user to update an older host and creates nothing", async () => {
    const user = userEvent.setup();
    vi.mocked(privateProjects.shareClaim).mockRejectedValue(
      new Error("Your host is on an older version. Update it, then try again."),
    );
    renderDetail();
    await confirmMakeShared(user);

    expect(
      await screen.findByText(
        "Your host is on an older version. Update it, then try again.",
      ),
    ).toBeInTheDocument();
    expect(api.createSharedProject).not.toHaveBeenCalled();
    expect(screen.queryByText("Shared project page")).not.toBeInTheDocument();
  });

  it("shows the server's message when the id was already shared or deleted", async () => {
    const user = userEvent.setup();
    const message =
      "This project has already been shared, or was shared and deleted. Make a new project instead.";
    vi.mocked(api.createSharedProject).mockRejectedValue(
      new ApiError(409, message),
    );
    vi.mocked(api.getProject).mockRejectedValue(new ApiError(404, "not found"));
    renderDetail();
    await confirmMakeShared(user);

    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.queryByText("Shared project page")).not.toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("treats a 409 as success when the project is already shared from this machine", async () => {
    const user = userEvent.setup();
    vi.mocked(api.createSharedProject).mockRejectedValue(
      new ApiError(409, "This project has already been shared"),
    );
    vi.mocked(api.getProject).mockResolvedValue({
      project: { ...project, owner_email: "alice@example.com" },
      sessions: [],
      hosts: [{ host_id: "host-laptop", owner_email: "alice@example.com" }],
    } as never);
    renderDetail();
    await confirmMakeShared(user);

    expect(await screen.findByText("Shared project page")).toBeInTheDocument();
    expect(
      await screen.findByText(
        "SCIM is now shared. Add members to invite teammates.",
      ),
    ).toBeInTheDocument();
  });

  it("recovers from a lost reply the same way", async () => {
    const user = userEvent.setup();
    vi.mocked(api.createSharedProject).mockRejectedValue(
      new TypeError("Failed to fetch"),
    );
    vi.mocked(api.getProject).mockResolvedValue({
      project: { ...project, owner_email: "alice@example.com" },
      sessions: [],
      hosts: [{ host_id: "host-laptop", owner_email: "alice@example.com" }],
    } as never);
    renderDetail();
    await confirmMakeShared(user);
    expect(await screen.findByText("Shared project page")).toBeInTheDocument();
  });

  it("does not claim success when the id is shared but not from this machine", async () => {
    const user = userEvent.setup();
    vi.mocked(api.createSharedProject).mockRejectedValue(
      new ApiError(409, "This project has already been shared, taken"),
    );
    vi.mocked(api.getProject).mockResolvedValue({
      project,
      sessions: [],
      hosts: [{ host_id: "someone-else" }],
    } as never);
    renderDetail();
    await confirmMakeShared(user);
    expect(
      await screen.findByText("This project has already been shared, taken"),
    ).toBeInTheDocument();
    expect(screen.queryByText("Shared project page")).not.toBeInTheDocument();
  });

  it("does not claim success when someone else's project lists this machine", async () => {
    const user = userEvent.setup();
    vi.mocked(api.createSharedProject).mockRejectedValue(
      new ApiError(409, "This project has already been shared, taken"),
    );
    vi.mocked(api.getProject).mockResolvedValue({
      project: { ...project, owner_email: "mallory@example.com" },
      sessions: [],
      hosts: [{ host_id: "host-laptop", owner_email: "mallory@example.com" }],
    } as never);
    renderDetail();
    await confirmMakeShared(user);
    expect(
      await screen.findByText("This project has already been shared, taken"),
    ).toBeInTheDocument();
    expect(screen.queryByText("Shared project page")).not.toBeInTheDocument();
  });

  it.each([404, 405])(
    "says the server is older when it answers %i",
    async (status) => {
      const user = userEvent.setup();
      vi.mocked(api.createSharedProject).mockRejectedValue(
        new ApiError(status, "nope"),
      );
      renderDetail();
      await confirmMakeShared(user);
      expect(
        await screen.findByText(
          "The server is on an older version. Try again after it's updated.",
        ),
      ).toBeInTheDocument();
      expect(api.getProject).not.toHaveBeenCalled();
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    },
  );

  it("sends at most 64 characters of a long non-ASCII machine label", async () => {
    const user = userEvent.setup();
    mockPaired = [{ ...HOST, label: "é".repeat(40) + "😀".repeat(40) }];
    renderDetail();
    await confirmMakeShared(user);
    await screen.findByText("Shared project page");
    const label = vi.mocked(api.createSharedProject).mock.calls[0][4];
    expect(Array.from(label)).toHaveLength(64);
  });

  it("keeps the user here when the shared project cannot be created", async () => {
    const user = userEvent.setup();
    vi.mocked(api.createSharedProject).mockRejectedValue(
      new ApiError(500, "server down"),
    );
    renderDetail();
    await confirmMakeShared(user);

    expect(
      await screen.findByText(/Could not make SCIM shared: server down/),
    ).toBeInTheDocument();
  });

  it("shows a link only when the server project exists and links this machine", async () => {
    vi.mocked(api.projects).mockResolvedValue([project]);
    vi.mocked(api.getProject).mockResolvedValue({
      project,
      sessions: [],
      hosts: [
        {
          host_id: "host-laptop",
          owner_email: "alice@example.com",
          host_descriptor: "chd1.KEY",
          label: "MacBook",
          linked_at: "2026-12-10T00:00:00Z",
        },
      ],
    } as never);
    renderDetail();

    const link = await screen.findByRole("link", {
      name: /Shared project: SCIM/,
    });
    expect(link).toHaveAttribute("href", `/projects/${project.id}`);
    expect(
      screen.queryByRole("button", { name: "Make shared" }),
    ).not.toBeInTheDocument();
  });

  it("still offers the button when the server project does not link this machine", async () => {
    vi.mocked(api.projects).mockResolvedValue([project]);
    vi.mocked(api.getProject).mockResolvedValue({
      project,
      sessions: [],
      hosts: [],
    } as never);
    renderDetail();

    expect(
      await screen.findByRole("button", { name: "Make shared" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("link", { name: /Shared project/ }),
    ).not.toBeInTheDocument();
  });
});
