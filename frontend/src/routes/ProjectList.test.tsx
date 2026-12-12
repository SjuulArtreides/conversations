import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { ProjectList } from "./ProjectList";
import { HostControlError } from "@/lib/hostControl";

let pairedHosts: Array<{ id: string; label: string; key?: string }> = [];
let sharedHostsList: Array<{
  id: string;
  label: string;
  key: string;
  ownerEmail?: string;
  authMode: "browser-key" | "passkey";
  addedAt: number;
}> = [];

vi.mock("@/lib/sharedHosts", async () => {
  const actual = await vi.importActual<typeof import("@/lib/sharedHosts")>(
    "@/lib/sharedHosts",
  );
  return {
    ...actual,
    useSharedHosts: () => sharedHostsList,
  };
});

vi.mock("@/lib/hostPairing", async () => {
  const actual = await vi.importActual<typeof import("@/lib/hostPairing")>(
    "@/lib/hostPairing",
  );
  return {
    ...actual,
    usePairedHosts: () => ({
      hosts: pairedHosts,
      active: pairedHosts[0]?.id ?? null,
    }),
  };
});

vi.mock("@/lib/useActiveHost", () => ({
  useActiveHost: () => pairedHosts[0]?.id ?? null,
}));

vi.mock("@/lib/privateProjects", () => ({
  privateProjects: {
    list: vi.fn(),
    listShared: vi.fn(),
    create: vi.fn(),
  },
}));

vi.mock("@/lib/hostControl", async () => {
  const actual = await vi.importActual<typeof import("@/lib/hostControl")>(
    "@/lib/hostControl",
  );
  return {
    ...actual,
    hostControl: {
      ...actual.hostControl,
      privateRead: vi.fn(),
    },
  };
});

vi.mock("@/lib/api", async () => {
  const actual = await vi.importActual<typeof import("@/lib/api")>("@/lib/api");
  return {
    ...actual,
    api: {
      projects: vi.fn().mockResolvedValue([]),
      createProject: vi.fn().mockResolvedValue({
        id: "p1",
        name: "Atreides",
        description: "House data",
        owner_email: null,
        session_count: 0,
        created_at: "2026-06-06T00:00:00Z",
        updated_at: "2026-06-06T00:00:00Z",
      }),
    },
  };
});

import { api } from "@/lib/api";
import { privateProjects } from "@/lib/privateProjects";
import { hostControl } from "@/lib/hostControl";

beforeEach(() => {
  vi.clearAllMocks();
  pairedHosts = [];
  sharedHostsList = [];
  vi.mocked(privateProjects.listShared).mockResolvedValue([]);
  vi.mocked(api.projects).mockResolvedValue([]);
  vi.mocked(hostControl.privateRead).mockResolvedValue([]);
});

describe("ProjectList create form", () => {
  it("sends name + description to createProject", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ProjectList />);

    await user.type(screen.getByLabelText("New project name"), "Atreides");
    await user.type(
      screen.getByLabelText("New project description"),
      "House data",
    );
    await user.click(screen.getByRole("button", { name: "Create project" }));

    await waitFor(() =>
      expect(api.createProject).toHaveBeenCalledWith("Atreides", "House data"),
    );
  });

  it("omits an empty description (sends undefined)", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ProjectList />);

    await user.type(screen.getByLabelText("New project name"), "Harkonnen");
    await user.click(screen.getByRole("button", { name: "Create project" }));

    await waitFor(() =>
      expect(api.createProject).toHaveBeenCalledWith("Harkonnen", undefined),
    );
  });

  it("sends organization visibility when toggled from default invite-only", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ProjectList />);

    await user.type(screen.getByLabelText("New project name"), "Org Project");
    await user.click(screen.getByRole("button", { name: "Organization" }));
    await user.click(screen.getByRole("button", { name: "Create project" }));

    await waitFor(() =>
      expect(api.createProject).toHaveBeenCalledWith(
        "Org Project",
        undefined,
        null,
        "organization",
      ),
    );
  });
});

describe("ProjectList multi-host private projects", () => {
  it("lists private projects across multiple paired hosts with host badges, active counts, and target-host creation", async () => {
    const user = userEvent.setup();
    pairedHosts = [
      { id: "host-laptop", label: "MacBook", key: "pk-laptop" },
      { id: "host-coder", label: "Coder", key: "pk-coder" },
    ];
    vi.mocked(privateProjects.list).mockImplementation(async (hostId) => {
      if (hostId === "host-laptop") {
        return [
          {
            id: "p-lap",
            name: "Local Experiments",
            description: "Quick prototypes",
            color: "blue",
            owner_email: null,
            session_count: 3,
            created_at: "2026-12-01T00:00:00Z",
            updated_at: "2026-12-10T10:00:00Z",
          },
        ];
      }
      return [
        {
          id: "p-cod",
          name: "Platform Rollout",
          description: "Cluster release work",
          color: "emerald",
          owner_email: null,
          session_count: 2,
          created_at: "2026-12-01T00:00:00Z",
          updated_at: "2026-12-10T12:00:00Z",
        },
      ];
    });
    vi.mocked(hostControl.privateRead).mockImplementation(async (hostId) => {
      if (hostId === "host-coder") {
        return [
          {
            id: "s1",
            agent: "opencode",
            cwd: "/work",
            title: "Active",
            messages: 5,
            last_activity: "2026-12-10T12:00:00Z",
            running: true,
            project_id: "p-cod",
          },
        ] as never;
      }
      return [] as never;
    });
    vi.mocked(privateProjects.create).mockResolvedValue({
      id: "p-new",
      name: "Benchmarks",
      description: null,
      color: "violet",
      owner_email: null,
      session_count: 0,
      created_at: "2026-12-10T13:00:00Z",
      updated_at: "2026-12-10T13:00:00Z",
    });

    renderWithProviders(<ProjectList />);

    expect(await screen.findByText("Platform Rollout")).toBeInTheDocument();
    expect(screen.getByText("Local Experiments")).toBeInTheDocument();
    expect(screen.getByText("1 active")).toBeInTheDocument();
    expect(screen.getAllByText("MacBook").length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText("Coder").length).toBeGreaterThanOrEqual(1);

    await user.selectOptions(
      screen.getByLabelText("Host for new private project"),
      "host-coder",
    );
    await user.type(
      screen.getByLabelText("New private project name"),
      "Benchmarks",
    );
    await user.click(screen.getAllByRole("button", { name: "Violet color" })[0]);
    await user.click(
      screen.getByRole("button", { name: "Create private project" }),
    );

    await waitFor(() =>
      expect(privateProjects.create).toHaveBeenCalledWith("host-coder", {
        name: "Benchmarks",
        description: undefined,
        color: "violet",
      }),
    );
  });

  it("keeps healthy host projects visible when another paired host is locked", async () => {
    pairedHosts = [
      { id: "host-laptop", label: "MacBook", key: "pk-laptop" },
      { id: "host-coder", label: "Coder", key: "pk-coder" },
    ];
    vi.mocked(privateProjects.list).mockImplementation(async (hostId) => {
      if (hostId === "host-laptop") {
        throw new HostControlError("Unlock required", "locked");
      }
      return [
        {
          id: "p-cod",
          name: "Coder Project",
          description: null,
          color: "cyan",
          owner_email: null,
          session_count: 1,
          created_at: "2026-12-01T00:00:00Z",
          updated_at: "2026-12-10T12:00:00Z",
        },
      ];
    });

    renderWithProviders(<ProjectList />);

    expect(await screen.findByText("Coder Project")).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Unlock with passkey" }),
    ).toBeInTheDocument();
  });

  it("shows private projects shared by colleagues from sharedHosts under Shared with me", async () => {
    sharedHostsList = [
      {
        id: "host-colleague",
        label: "sjuul@acme.dev",
        key: "pk-sjuul",
        ownerEmail: "sjuul@acme.dev",
        authMode: "browser-key",
        addedAt: 1,
      },
    ];
    vi.mocked(privateProjects.listShared).mockResolvedValue([
      {
        id: "p-shared-1",
        name: "Release Prep",
        description: "Checklist",
        color: "emerald",
        owner_email: null,
        session_count: 3,
        created_at: "2026-12-10T00:00:00Z",
        updated_at: "2026-12-12T00:00:00Z",
      },
    ]);

    renderWithProviders(<ProjectList />);

    const section = await screen.findByTestId("shared-with-me-projects-section");
    expect(section).toHaveTextContent("Release Prep");
    expect(section).toHaveTextContent("sjuul@acme.dev");
    const link = screen.getByRole("link", { name: /Release Prep/i });
    expect(link).toHaveAttribute(
      "href",
      "/shared/project/p-shared-1?host=host-colleague",
    );
  });

  it("deduplicates local host projects linked to a server shared project and joins their badges and active counts", async () => {
    pairedHosts = [
      { id: "host-laptop", label: "MacBook", key: "pk-laptop" },
      { id: "host-coder", label: "Coder", key: "pk-coder" },
    ];
    vi.mocked(api.projects).mockResolvedValue([
      {
        id: "shared-uuid-1",
        name: "Platform Rollout",
        description: "Joined across devices",
        color: "emerald",
        owner_email: "robert@acme.dev",
        visibility: "restricted",
        host_count: 2,
        session_count: 0,
        created_at: "2026-12-10T00:00:00Z",
        updated_at: "2026-12-12T00:00:00Z",
      },
    ]);
    vi.mocked(privateProjects.list).mockImplementation(async (hostId) => [
      {
        id: "shared-uuid-1",
        name: "Platform Rollout",
        description: null,
        color: "emerald",
        owner_email: null,
        session_count: hostId === "host-laptop" ? 2 : 1,
        created_at: "2026-12-10T00:00:00Z",
        updated_at: "2026-12-12T00:00:00Z",
      },
    ]);
    vi.mocked(hostControl.privateRead).mockResolvedValue([
      {
        id: "sess-1",
        running: true,
        project_id: "shared-uuid-1",
      },
    ] as never);

    renderWithProviders(<ProjectList />);

    await screen.findByText("Platform Rollout");
    const sharedSection = screen.getByTestId("shared-projects-section");
    await waitFor(() => {
      expect(sharedSection).toHaveTextContent("MacBook");
      expect(sharedSection).toHaveTextContent("Coder");
      expect(sharedSection).toHaveTextContent("2 active");
      expect(sharedSection).toHaveTextContent("3 sessions");
    });

    // Duplicate local copies are hidden from the Private projects section.
    const privateSection = screen.getByTestId("private-projects-section");
    expect(privateSection).not.toHaveTextContent("Platform Rollout");
  });
});
