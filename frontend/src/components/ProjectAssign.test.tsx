import { useState } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { ProjectAssign } from "./ProjectAssign";

vi.mock("@/lib/api", () => ({
  api: {
    authConfig: vi.fn(),
    projects: vi.fn(),
    getProject: vi.fn(),
    linkProjectHost: vi.fn(),
    createProject: vi.fn(),
    setSessionProject: vi.fn().mockResolvedValue({ project_id: null }),
  },
}));

import { api } from "@/lib/api";
import { privateProjects } from "@/lib/privateProjects";

const projects = [
  {
    id: "p1",
    name: "Atreides",
    description: null,
    owner_email: null,
    session_count: 1,
    created_at: "2026-06-06T00:00:00Z",
    updated_at: "2026-06-06T00:00:00Z",
  },
  {
    id: "p2",
    name: "Harkonnen",
    description: null,
    owner_email: null,
    session_count: 0,
    created_at: "2026-06-06T00:00:00Z",
    updated_at: "2026-06-06T00:00:00Z",
  },
];

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.authConfig).mockResolvedValue(null);
  vi.mocked(api.projects).mockResolvedValue(projects);
});

describe("ProjectAssign combobox", () => {
  it("filters to a matching project and assigns it on click", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ProjectAssign sessionId="s1" projectId={null} />);

    const input = await screen.findByLabelText("Assign to project");
    await user.click(input);
    await user.type(input, "Hark");

    // Filtered: Harkonnen visible, Atreides hidden.
    const option = await screen.findByRole("button", { name: "Harkonnen" });
    expect(
      screen.queryByRole("button", { name: "Atreides" }),
    ).not.toBeInTheDocument();

    await user.click(option);
    expect(api.setSessionProject).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.setSessionProject).toHaveBeenCalledWith("s1", "p2"),
    );
    expect(api.createProject).not.toHaveBeenCalled();
  });

  it("links the paired machine and retries setup before assigning a shared project", async () => {
    const user = userEvent.setup();
    const host = { id: "H".repeat(43), key: "verified-key", label: "Coder" };
    const email = "owner@example.com";
    const project = { ...projects[0], visibility: "organization" as const };
    const linkedHost = {
      host_id: host.id, owner_email: email, host_descriptor: host.key,
      label: host.label, linked_at: project.created_at,
    };
    localStorage.setItem("conversations.hosts", JSON.stringify({ hosts: [host] }));
    const list = vi.spyOn(privateProjects, "list")
      .mockResolvedValue([{ ...project, id: "local-atreides" }]);
    const create = vi.spyOn(privateProjects, "create")
      .mockRejectedValueOnce(new Error("Host went offline"))
      .mockResolvedValueOnce(project);
    const assign = vi.spyOn(privateProjects, "assign").mockResolvedValue({ project_id: project.id });
    vi.mocked(api.authConfig).mockResolvedValue({
      google_enabled: false, password_enabled: true, user: { email, display_name: null },
    });
    let linked = false;
    vi.mocked(api.projects).mockResolvedValue([project]);
    vi.mocked(api.getProject).mockImplementation(async () => ({
      project, hosts: linked ? [linkedHost] : [], sessions: [],
    }));
    vi.mocked(api.linkProjectHost).mockImplementation(async () => {
      linked = true;
      return linkedHost;
    });

    try {
      renderWithProviders(<ProjectAssign sessionId="s1" hostId={host.id} projectId={null} />);
      const input = screen.getByRole("combobox");
      await waitFor(() => expect(input).toBeEnabled());
      await user.click(input);
      const hosted = await screen.findByRole("button", { name: /Atreides.*Across machines/ });
      await user.type(input, "Atreides{Enter}");
      const save = screen.getByRole("button", { name: "Save" });
      expect(save).toBeDisabled();
      expect(screen.getByRole("button", { name: /Atreides.*This machine/ })).toBeVisible();
      await user.click(hosted);
      await user.click(save);
      expect(await screen.findByText(/Anyone signed in/)).toBeVisible();
      expect(api.linkProjectHost).not.toHaveBeenCalled();
      await user.click(screen.getByRole("button", { name: "Link and move session" }));
      expect(await screen.findByText(/Host went offline/)).toBeVisible();
      expect(assign).not.toHaveBeenCalled();
      await user.click(save);
      await waitFor(() => expect(assign).toHaveBeenCalledWith(host.id, "s1", project.id));
      expect(api.linkProjectHost).toHaveBeenCalledTimes(1);
      expect(create).toHaveBeenLastCalledWith(host.id, expect.objectContaining({ id: project.id }));
      expect(api.setSessionProject).not.toHaveBeenCalled();
    } finally {
      localStorage.removeItem("conversations.hosts");
      vi.mocked(api.authConfig).mockReset();
      list.mockRestore();
      create.mockRestore();
      assign.mockRestore();
    }
  });

  it("typing an exact existing name + Enter assigns it (no create)", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ProjectAssign sessionId="s1" projectId={null} />);

    const input = await screen.findByLabelText("Assign to project");
    await user.click(input);
    await user.type(input, "Atreides{Enter}");

    expect(api.setSessionProject).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.setSessionProject).toHaveBeenCalledWith("s1", "p1"),
    );
    expect(api.createProject).not.toHaveBeenCalled();
  });

  it.each(["click", "Enter"])(
    "stages a new project via %s and creates it on Save",
    async (method) => {
      vi.mocked(api.createProject).mockResolvedValue({
        id: "p3",
        name: "Corrino",
        description: null,
        owner_email: null,
        session_count: 0,
        created_at: "2026-06-06T00:00:00Z",
        updated_at: "2026-06-06T00:00:00Z",
      });
      vi.mocked(api.setSessionProject).mockResolvedValue({ project_id: "p3" });

      const user = userEvent.setup();
      renderWithProviders(<ProjectAssign sessionId="s1" projectId={null} />);

      const input = await screen.findByLabelText("Assign to project");
      await user.click(input);
      await user.type(input, " Corrino ");
      if (method === "Enter") {
        await user.keyboard("{Enter}");
      } else {
        await user.click(screen.getByRole("button", { name: "Create “Corrino”" }));
      }

      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(input).toHaveAttribute("placeholder", "Corrino");
      expect(api.createProject).not.toHaveBeenCalled();
      expect(api.setSessionProject).not.toHaveBeenCalled();
      await user.click(screen.getByRole("button", { name: "Save" }));
      await waitFor(() =>
        expect(api.createProject).toHaveBeenCalledWith("Corrino"),
      );
      await waitFor(() =>
        expect(api.setSessionProject).toHaveBeenCalledWith("s1", "p3"),
      );
    },
  );

  it("clears the assignment via the No project affordance", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ProjectAssign sessionId="s1" projectId="p1" />);

    const input = await screen.findByLabelText("Assign to project");
    await user.click(input);
    await user.click(await screen.findByRole("button", { name: "No project" }));

    expect(api.setSessionProject).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.setSessionProject).toHaveBeenCalledWith("s1", null),
    );
  });
  it("follows later assignments after saving, while preserving an unsaved choice", async () => {
    const user = userEvent.setup();
    function Harness() {
      const [project, setProject] = useState<string | null>(null);
      return (
        <>
          <ProjectAssign sessionId="s1" projectId={project} />
          <button onClick={() => setProject("p1")}>External Atreides</button>
          <button onClick={() => setProject("p2")}>External Harkonnen</button>
        </>
      );
    }
    renderWithProviders(<Harness />);
    const input = await screen.findByLabelText("Assign to project");
    await user.click(input);
    await user.click(await screen.findByRole("button", { name: "Harkonnen" }));
    await user.click(screen.getByRole("button", { name: "External Atreides" }));
    expect(input).toHaveAttribute("placeholder", "Harkonnen");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(api.setSessionProject).toHaveBeenCalledWith("s1", "p2"),
    );
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Save" })).toBeDisabled(),
    );
    await user.click(
      screen.getByRole("button", { name: "External Harkonnen" }),
    );
    expect(input).toHaveAttribute("placeholder", "Harkonnen");
    await user.click(screen.getByRole("button", { name: "External Atreides" }));
    expect(input).toHaveAttribute("placeholder", "Atreides");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });
});
