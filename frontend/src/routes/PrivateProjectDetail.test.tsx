import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router-dom";
import { renderWithProviders } from "@/test/utils";
import { PrivateProjectDetail } from "./PrivateProjectDetail";
import type { Project } from "@/lib/types";
import type { SessionEntry } from "@/lib/privateChannel";

const mockProjects: Project[] = [
  {
    id: "proj-1",
    name: "Ontology Work",
    description: "Schema and rollout tasks",
    color: "emerald",
    owner_email: null,
    session_count: 2,
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-10T00:00:00Z",
  },
];

let mockSessions: SessionEntry[] = [];

vi.mock("@/lib/privateProjects", () => ({
  privateProjects: {
    list: vi.fn(),
    update: vi.fn(),
    delete: vi.fn(),
    assign: vi.fn(),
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
      startSession: vi.fn(),
      reopenSession: vi.fn(),
      privateRead: vi.fn(),
    },
  };
});

vi.mock("@/routes/PrivateSessions", () => ({
  useHostSessions: () => ({
    data: mockSessions,
    ...mockSessionsState,
  }),
}));

vi.mock("@/components/HostActions", () => ({
  defaultSettingsQuery: () => ({
    queryKey: ["user-settings"],
    queryFn: async () => ({ default_agent: "opencode" }),
  }),
  waitForLive: vi.fn(),
}));

import { privateProjects } from "@/lib/privateProjects";
import { hostControl } from "@/lib/hostControl";
import { waitForLive } from "@/components/HostActions";
import {
  noteSessionProjectsSupport,
  resetSessionProjectsSupport,
} from "@/lib/privateChannel";

let mockSessionsState = {
  isLoading: false,
  archiveLoading: false,
  isError: false,
  error: null as Error | null,
  refetch: vi.fn(),
};

beforeEach(() => {
  vi.clearAllMocks();
  resetSessionProjectsSupport();
  mockSessionsState = {
    isLoading: false,
    archiveLoading: false,
    isError: false,
    error: null,
    refetch: vi.fn(),
  };
  mockSessions = [
    {
      id: "sess-live",
      agent: "opencode",
      cwd: "/Users/robert/arrakis",
      title: "Active schema check",
      messages: 12,
      last_activity: "2026-12-10T12:00:00Z",
      running: true,
      readiness: "ready",
      project_id: "proj-1",
    },
    {
      id: "sess-stopped",
      agent: "claude",
      cwd: "/Users/robert/arrakis/conversations",
      title: "Stopped investigation",
      messages: 8,
      last_activity: "2026-12-09T10:00:00Z",
      running: false,
      reopenable: true,
      project_id: "proj-1",
    },
    {
      id: "sess-other",
      agent: "codex",
      cwd: "/Users/robert/other",
      title: "Unrelated session",
      messages: 3,
      last_activity: "2026-12-09T09:00:00Z",
      running: false,
      project_id: null,
    },
  ];
  vi.mocked(privateProjects.list).mockResolvedValue(mockProjects);
  vi.mocked(privateProjects.update).mockResolvedValue({
    ...mockProjects[0],
    name: "Ontology v2",
    color: "amber",
  });
  vi.mocked(privateProjects.delete).mockResolvedValue(undefined);
  vi.mocked(privateProjects.assign).mockResolvedValue({ project_id: "proj-1" });
});

function renderDetail() {
  return renderWithProviders(
    <Routes>
      <Route
        path="/projects/private/:hostId/:projectId"
        element={<PrivateProjectDetail />}
      />
      <Route path="/projects" element={<div>Projects index</div>} />
      <Route path="/private/:id" element={<div>Private session target</div>} />
    </Routes>,
    { route: "/projects/private/host-laptop/proj-1" },
  );
}

describe("PrivateProjectDetail", () => {
  it("separates active and stopped project sessions and supports one-click Reopen", async () => {
    const user = userEvent.setup();
    vi.mocked(hostControl.reopenSession).mockResolvedValue({ delivered: true });
    vi.mocked(waitForLive).mockResolvedValue("sess-stopped");

    renderDetail();

    expect(await screen.findByText("Ontology Work")).toBeInTheDocument();
    expect(screen.getByText("Active schema check")).toBeInTheDocument();
    expect(screen.getByText("Stopped investigation")).toBeInTheDocument();
    expect(screen.queryByText("Unrelated session")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Reopen" }));

    await waitFor(() =>
      expect(hostControl.reopenSession).toHaveBeenCalledWith(
        "sess-stopped",
        "host-laptop",
      ),
    );
    expect(
      await screen.findByText("Private session target"),
    ).toBeInTheDocument();
  });

  it("edits project name, description, and color via privateProjects.update", async () => {
    const user = userEvent.setup();
    renderDetail();

    await user.click(await screen.findByRole("button", { name: "Edit" }));
    const nameInput = screen.getByLabelText("Project name");
    await user.clear(nameInput);
    await user.type(nameInput, "Ontology v2");
    await user.click(screen.getByRole("button", { name: "Amber color" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(privateProjects.update).toHaveBeenCalledWith(
        "host-laptop",
        "proj-1",
        {
          name: "Ontology v2",
          description: "Schema and rollout tasks",
          color: "amber",
        },
      ),
    );
  });

  it("requires confirmation before deleting and navigates back to /projects", async () => {
    const user = userEvent.setup();
    renderDetail();

    await user.click(await screen.findByRole("button", { name: "Delete" }));
    expect(privateProjects.delete).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Delete project" }));
    await waitFor(() =>
      expect(privateProjects.delete).toHaveBeenCalledWith(
        "host-laptop",
        "proj-1",
      ),
    );
    expect(await screen.findByText("Projects index")).toBeInTheDocument();
  });

  it("starts a new session on the host and assigns it to this project", async () => {
    const user = userEvent.setup();
    vi.mocked(hostControl.startSession).mockResolvedValue({
      delivered: true,
      sessionId: "sess-new",
    });
    vi.mocked(waitForLive).mockResolvedValue("sess-new");

    renderDetail();

    await user.click(
      await screen.findByRole("button", { name: "New session in project" }),
    );

    await waitFor(() =>
      expect(hostControl.startSession).toHaveBeenCalledWith(
        "opencode",
        undefined,
        "host-laptop",
      ),
    );
    expect(privateProjects.assign).toHaveBeenCalledWith(
      "host-laptop",
      "sess-new",
      "proj-1",
    );
    expect(
      await screen.findByText("Private session target"),
    ).toBeInTheDocument();
  });

  it("warns gracefully only when an older host refused sessions.list projects support", async () => {
    noteSessionProjectsSupport("host-laptop", false);
    mockSessions = [
      {
        id: "sess-old",
        agent: "claude",
        cwd: "/repo",
        title: "Legacy host session",
        messages: 2,
        last_activity: "2026-12-09T09:00:00Z",
        running: false,
      },
    ];
    renderDetail();
    expect(
      await screen.findByText(/Update Conversations on this host/),
    ).toBeInTheDocument();
  });

  it("surfaces session-loading errors instead of pretending the project is empty", async () => {
    mockSessions = [];
    mockSessionsState = {
      ...mockSessionsState,
      isError: true,
      error: new Error("Host offline"),
    };
    renderDetail();
    expect(
      await screen.findByText("Could not load project sessions"),
    ).toBeInTheDocument();
    expect(screen.getByText("Host offline")).toBeInTheDocument();
  });

  it("removes a session from the project via the Remove button", async () => {
    const user = userEvent.setup();
    renderDetail();

    const removeButtons = await screen.findAllByRole("button", {
      name: "Remove",
    });
    await user.click(removeButtons[0]);
    await waitFor(() =>
      expect(privateProjects.assign).toHaveBeenCalledWith(
        "host-laptop",
        "sess-live",
        null,
      ),
    );
  });
});
