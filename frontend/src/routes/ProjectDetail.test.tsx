import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router-dom";
import { renderWithProviders } from "@/test/utils";
import { ProjectDetail } from "./ProjectDetail";

let mockPairedHosts: Array<{ id: string; key: string; label: string }> = [];
let mockSharedHosts: Array<{
  id: string;
  key: string;
  label: string;
  ownerEmail?: string;
  authMode: "browser-key" | "passkey";
  addedAt: number;
}> = [];

vi.mock("@/lib/hostPairing", async () => {
  const actual = await vi.importActual<typeof import("@/lib/hostPairing")>(
    "@/lib/hostPairing",
  );
  return {
    ...actual,
    usePairedHosts: () => ({ hosts: mockPairedHosts, active: null }),
  };
});

vi.mock("@/lib/sharedHosts", async () => {
  const actual = await vi.importActual<typeof import("@/lib/sharedHosts")>(
    "@/lib/sharedHosts",
  );
  return {
    ...actual,
    useSharedHosts: () => mockSharedHosts,
    saveSharedHost: vi.fn(),
  };
});

vi.mock("@/lib/hostStatements", async () => {
  const actual = await vi.importActual<typeof import("@/lib/hostStatements")>(
    "@/lib/hostStatements",
  );
  return {
    ...actual,
    parseDescriptor: vi.fn(async (descriptor: string) => {
      if (descriptor === "chd1.sjuulkey") {
        return { id: "host-sjuul", key: "sjuulkey" };
      }
      if (descriptor === "chd1.spoofedkey") {
        return { id: "host-attacker", key: "spoofedkey" };
      }
      return { id: "host-unknown", key: descriptor };
    }),
  };
});

vi.mock("@/lib/privateProjects", () => ({
  privateProjects: {
    list: vi.fn().mockResolvedValue([]),
    listShared: vi.fn().mockResolvedValue([]),
    listPeers: vi.fn().mockResolvedValue({ agent_public_key: null, peers: [] }),
    addPeer: vi.fn().mockResolvedValue(undefined),
    removePeer: vi.fn().mockResolvedValue(undefined),
    create: vi.fn().mockResolvedValue({ id: "p1", name: "Atreides" }),
    assign: vi.fn().mockResolvedValue({ project_id: "p1" }),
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
      privateRead: vi.fn().mockResolvedValue([]),
    },
  };
});

vi.mock("@/lib/api", async () => {
  const actual = await vi.importActual<typeof import("@/lib/api")>("@/lib/api");
  return {
    ...actual,
    api: {
      authConfig: vi.fn().mockResolvedValue(null),
      getProject: vi.fn(),
      updateProject: vi.fn().mockResolvedValue({}),
      deleteProject: vi.fn(),
      addProjectMember: vi.fn().mockResolvedValue({
        email: "sjuul@acme.dev",
        role: "member",
        added_at: "2026-12-12T00:00:00Z",
      }),
      setProjectMemberRole: vi.fn().mockResolvedValue({
        email: "sjuul@acme.dev",
        role: "owner",
        added_at: "2026-12-12T00:00:00Z",
      }),
      removeProjectMember: vi.fn().mockResolvedValue(undefined),
      linkProjectHost: vi.fn().mockResolvedValue({
        host_id: "host-coder",
        owner_email: "robert@acme.dev",
        host_descriptor: "chd1.coderkey",
        label: "Coder",
        linked_at: "2026-12-12T00:00:00Z",
      }),
      unlinkProjectHost: vi.fn().mockResolvedValue(undefined),
    },
  };
});

// Keep the embedded ChatPanel inert.
vi.mock("@/lib/useLlmStatus", () => ({
  useLlmStatus: () => ({ enabled: false, model: null, isLoading: false }),
}));

import { api } from "@/lib/api";
import { privateProjects } from "@/lib/privateProjects";
import { hostControl } from "@/lib/hostControl";
import { saveSharedHost } from "@/lib/sharedHosts";

const projectDetail = {
  project: {
    id: "p1",
    name: "Atreides",
    description: "House data and logistics",
    owner_email: null,
    session_count: 0,
    created_at: "2026-06-06T00:00:00Z",
    updated_at: "2026-06-06T00:00:00Z",
  },
  sessions: [],
};

beforeEach(() => {
  vi.clearAllMocks();
  mockPairedHosts = [];
  mockSharedHosts = [];
  vi.mocked(api.getProject).mockResolvedValue(projectDetail);
  vi.mocked(privateProjects.list).mockResolvedValue([]);
  vi.mocked(privateProjects.listShared).mockResolvedValue([]);
  vi.mocked(hostControl.privateRead).mockResolvedValue([]);
});

function renderDetail() {
  return renderWithProviders(
    <Routes>
      <Route path="/projects/:id" element={<ProjectDetail />} />
    </Routes>,
    { route: "/projects/p1" },
  );
}

describe("ProjectDetail description", () => {
  it("renders the project description", async () => {
    renderDetail();
    expect(
      await screen.findByText("House data and logistics"),
    ).toBeInTheDocument();
  });

  it("edits name + description and PUTs both", async () => {
    const user = userEvent.setup();
    renderDetail();

    await user.click(await screen.findByRole("button", { name: "Edit" }));

    const desc = screen.getByLabelText("Project description");
    await user.clear(desc);
    await user.type(desc, "Updated charter");
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(api.updateProject).toHaveBeenCalledWith("p1", {
        name: "Atreides",
        description: "Updated charter",
      }),
    );
  });

  it("manages members (add, promote, last-owner guard) and links multiple own machines (MacBook + Coder)", async () => {
    const user = userEvent.setup();
    mockPairedHosts = [
      { id: "host-mac", key: "mackey", label: "MacBook" },
      { id: "host-coder", key: "coderkey", label: "Coder" },
    ];
    vi.mocked(api.getProject).mockResolvedValue({
      project: {
        ...projectDetail.project,
        visibility: "restricted",
        host_count: 1,
      },
      sessions: [],
      viewer_role: "owner",
      members: [
        {
          email: "robert@acme.dev",
          role: "owner",
          added_at: "2026-12-12T00:00:00Z",
        },
        {
          email: "sjuul@acme.dev",
          role: "member",
          added_at: "2026-12-12T00:00:00Z",
        },
      ],
      hosts: [
        {
          host_id: "host-mac",
          owner_email: "robert@acme.dev",
          host_descriptor: "chd1.mackey",
          label: "MacBook",
          linked_at: "2026-12-12T00:00:00Z",
        },
        {
          host_id: "host-sjuul",
          owner_email: "sjuul@acme.dev",
          host_descriptor: "chd1.sjuulkey",
          label: "Sjuul Laptop",
          linked_at: "2026-12-12T00:00:00Z",
        },
      ],
    });
    vi.mocked(hostControl.privateRead).mockResolvedValue([
      {
        id: "sess-mac-1",
        agent: "claude",
        cwd: "/repo/conversations",
        title: "Local MacBook session",
        messages: 5,
        last_activity: "2026-12-12T01:00:00Z",
        running: true,
        project_id: "p1",
      },
    ] as never);

    renderDetail();

    // Last owner cannot be demoted or removed while ownerCount === 1.
    expect(
      await screen.findByRole("button", { name: "Demote to member" }),
    ).toBeDisabled();

    // Promote sjuul@acme.dev to owner.
    await user.click(screen.getByRole("button", { name: "Promote to owner" }));
    await waitFor(() => {
      expect(api.setProjectMemberRole).toHaveBeenCalledWith(
        "p1",
        "sjuul@acme.dev",
        "owner",
      );
    });

    // Link second own machine (Coder) to this same shared project!
    await user.click(screen.getByRole("button", { name: "Link Coder" }));
    await waitFor(() => {
      expect(privateProjects.create).toHaveBeenCalledWith("host-coder", {
        id: "p1",
        name: "Atreides",
        description: "House data and logistics",
        color: null,
      });
      expect(api.linkProjectHost).toHaveBeenCalledWith(
        "p1",
        "chd1.coderkey",
        "Coder",
      );
    });

    // Connect to Sjuul's linked host via 1-click Connect -> saves to sharedHosts!
    await user.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => {
      expect(saveSharedHost).toHaveBeenCalledWith("chd1.sjuulkey", {
        ownerEmail: "sjuul@acme.dev",
        authMode: "browser-key",
      });
    });

    // Combined session list displays live session from MacBook linking to /private/:id?host=host-mac.
    const sessionLink = await screen.findByRole("link", {
      name: /Local MacBook session/i,
    });
    expect(sessionLink).toHaveAttribute(
      "href",
      "/private/sess-mac-1?host=host-mac",
    );
  });

  it("clears previous project's host sessions when navigating to another project with no linked hosts", async () => {
    const user = userEvent.setup();
    mockPairedHosts = [{ id: "host-mac", key: "mackey", label: "MacBook" }];
    vi.mocked(api.getProject).mockImplementation(async (pid) => {
      if (pid === "p1") {
        return {
          project: { ...projectDetail.project, id: "p1", name: "Alpha" },
          sessions: [],
          hosts: [
            {
              host_id: "host-mac",
              owner_email: "robert@acme.dev",
              host_descriptor: "chd1.mackey",
              label: "MacBook",
              linked_at: "2026-12-12T00:00:00Z",
            },
          ],
        };
      }
      return {
        project: { ...projectDetail.project, id: "p2", name: "Beta" },
        sessions: [],
        hosts: [],
      };
    });
    vi.mocked(hostControl.privateRead).mockResolvedValue([
      {
        id: "sess-alpha",
        agent: "claude",
        cwd: "/repo/alpha",
        title: "Alpha secret session",
        messages: 1,
        last_activity: "2026-12-12T01:00:00Z",
        running: true,
        project_id: "p1",
      },
    ] as never);

    const { Link } = await import("react-router-dom");
    renderWithProviders(
      <>
        <Link to="/projects/p2">Go to Beta</Link>
        <Routes>
          <Route path="/projects/:id" element={<ProjectDetail />} />
        </Routes>
      </>,
      { route: "/projects/p1" },
    );

    expect(await screen.findByText("Alpha secret session")).toBeInTheDocument();

    await user.click(screen.getByRole("link", { name: "Go to Beta" }));
    expect(await screen.findByText("Beta")).toBeInTheDocument();
    expect(screen.queryByText("Alpha secret session")).not.toBeInTheDocument();
  });

  it("drops cached colleague sessions immediately when the host revokes project access", async () => {
    mockSharedHosts = [
      {
        id: "host-sjuul",
        key: "sjuulkey",
        label: "Sjuul Laptop",
        ownerEmail: "sjuul@acme.dev",
        authMode: "browser-key",
        addedAt: 1,
      },
    ];
    vi.mocked(api.getProject).mockResolvedValue({
      project: { ...projectDetail.project, id: "p1", name: "Atreides" },
      sessions: [],
      hosts: [
        {
          host_id: "host-sjuul",
          owner_email: "sjuul@acme.dev",
          host_descriptor: "chd1.sjuulkey",
          label: "Sjuul Laptop",
          linked_at: "2026-12-12T00:00:00Z",
        },
      ],
    });
    vi.mocked(privateProjects.listShared).mockResolvedValueOnce([
      {
        ...projectDetail.project,
        id: "p1",
      },
    ]);
    vi.mocked(hostControl.privateRead).mockResolvedValue([
      {
        id: "sess-sjuul-1",
        agent: "claude",
        cwd: "/repo/sjuul",
        title: "Sjuul private session",
        messages: 2,
        last_activity: "2026-12-12T01:00:00Z",
        running: true,
        project_id: "p1",
      },
    ] as never);

    const { queryClient } = renderDetail();
    expect(
      await screen.findByText("Sjuul private session"),
    ).toBeInTheDocument();
    expect(screen.getByText("External · sjuul@acme.dev")).toBeInTheDocument();

    // Host revokes project grant -> listShared returns [] -> session disappears immediately.
    vi.mocked(privateProjects.listShared).mockResolvedValue([]);
    await queryClient.invalidateQueries({
      queryKey: ["shared-project", "p1", "colleague-probe", "host-sjuul"],
    });

    await waitFor(() => {
      expect(
        screen.queryByText("Sjuul private session"),
      ).not.toBeInTheDocument();
    });
  });

  it("asks explicit confirmation showing real local name before adopting a pre-existing local project ID", async () => {
    const user = userEvent.setup();
    mockPairedHosts = [{ id: "host-coder", key: "coderkey", label: "Coder" }];
    vi.mocked(api.getProject).mockResolvedValue({
      project: {
        ...projectDetail.project,
        id: "p1",
        name: "Server Harmless Name",
      },
      sessions: [],
      viewer_role: "owner",
      members: [],
      hosts: [],
    });
    vi.mocked(privateProjects.list).mockResolvedValue([
      {
        ...projectDetail.project,
        id: "p1",
        name: "Secret Local Project",
      },
    ]);

    renderDetail();
    await user.click(await screen.findByRole("button", { name: "Link Coder" }));

    const confirmBox = await screen.findByTestId("confirm-adopt-local-project");
    expect(confirmBox).toHaveTextContent("Secret Local Project");
    expect(api.linkProjectHost).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Confirm & link" }));
    await waitFor(() => {
      expect(api.linkProjectHost).toHaveBeenCalledWith(
        "p1",
        "chd1.coderkey",
        "Coder",
      );
    });
    expect(privateProjects.create).not.toHaveBeenCalled();
  });

  it("refuses Connect when a server host_descriptor does not match its claimed host_id", async () => {
    const user = userEvent.setup();
    vi.mocked(api.getProject).mockResolvedValue({
      project: projectDetail.project,
      sessions: [],
      hosts: [
        {
          host_id: "host-sjuul",
          owner_email: "sjuul@acme.dev",
          host_descriptor: "chd1.spoofedkey",
          label: "Spoofed Host",
          linked_at: "2026-12-12T00:00:00Z",
        },
      ],
    });

    renderDetail();
    await user.click(await screen.findByRole("button", { name: "Connect" }));
    await waitFor(() => {
      expect(saveSharedHost).not.toHaveBeenCalled();
    });
  });

  it("toggles colleague MCP agent search using the saved host key and displays the verifiable 6-word agent safety code", async () => {
    const user = userEvent.setup();
    const { shareCode } = await import("@/lib/pairCode");
    const agentPub = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    const expectedCode = await shareCode("sjuulkey", agentPub);

    mockPairedHosts = [{ id: "host-mac", key: "mackey", label: "MacBook" }];
    mockSharedHosts = [
      {
        id: "host-sjuul",
        key: "sjuulkey",
        label: "Sjuul Laptop",
        ownerEmail: "sjuul@acme.dev",
        authMode: "browser-key",
        addedAt: 1,
      },
    ];
    vi.mocked(api.getProject).mockResolvedValue({
      project: { ...projectDetail.project, id: "p1", name: "Atreides" },
      sessions: [],
      hosts: [
        {
          host_id: "host-mac",
          owner_email: "robert@acme.dev",
          host_descriptor: "chd1.mackey",
          label: "MacBook",
          linked_at: "2026-12-12T00:00:00Z",
        },
        {
          host_id: "host-sjuul",
          owner_email: "sjuul@acme.dev",
          host_descriptor: "chd1.spoofedkey",
          label: "Sjuul Laptop",
          linked_at: "2026-12-12T00:00:00Z",
        },
      ],
    });
    vi.mocked(privateProjects.listShared).mockResolvedValue([
      { ...projectDetail.project, id: "p1" },
    ]);
    let pinned = false;
    vi.mocked(privateProjects.listPeers).mockImplementation(async () => ({
      agent_public_key: agentPub,
      peers: pinned
        ? [
            {
              host_id: "host-sjuul",
              label: "Sjuul Laptop",
              fingerprint: "sjuul-fp",
              added_at: 100,
            },
          ]
        : [],
    }));
    vi.mocked(privateProjects.addPeer).mockImplementation(async () => {
      pinned = true;
    });
    vi.mocked(privateProjects.removePeer).mockImplementation(async () => {
      pinned = false;
    });

    renderDetail();
    // Click Enable agent search: must pin the SAVED sharedHost key (`chd1.sjuulkey`),
    // NOT the server-supplied `chd1.spoofedkey`.
    await user.click(
      await screen.findByRole("button", { name: "Enable agent search" }),
    );
    await waitFor(() => {
      expect(privateProjects.addPeer).toHaveBeenCalledWith(
        "host-mac",
        "p1",
        "chd1.sjuulkey",
        "Sjuul Laptop",
      );
    });

    // Verifiable 6-word safety code matching shareCode(savedHostKey, ownAgentPub) appears.
    const codeBox = await screen.findByTestId("colleague-agent-code-host-sjuul");
    expect(codeBox).toHaveTextContent(expectedCode);

    // Disable agent search removes the peer pin.
    await user.click(
      await screen.findByRole("button", { name: "Disable agent search" }),
    );
    await waitFor(() => {
      expect(privateProjects.removePeer).toHaveBeenCalledWith(
        "host-mac",
        "p1",
        "host-sjuul",
      );
    });
  });
});
