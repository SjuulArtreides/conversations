import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { SharedProject } from "./SharedProject";
import { hostControl } from "@/lib/hostControl";
import { privateProjects } from "@/lib/privateProjects";
import * as hostStatements from "@/lib/hostStatements";
import * as hostPairing from "@/lib/hostPairing";
import * as sharedHosts from "@/lib/sharedHosts";
import * as pairCode from "@/lib/pairCode";
import * as browserPub from "@/lib/browserPublication";
import * as localHostModule from "@/lib/localHost";

const PROJECT_ID = "22222222-2222-4222-8222-222222222222";
const HOST_ID = "host-robert";
const HOST_KEY = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI";

function renderRoute(initialEntry: string) {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={[initialEntry]}>
        <Routes>
          <Route path="/shared/project/:id" element={<SharedProject />} />
          <Route
            path="/projects/private/:hostId/:projectId"
            element={<div data-testid="own-project-route">Own project</div>}
          />
          <Route
            path="/private/:id"
            element={<div data-testid="private-session-route">Session</div>}
          />
          <Route path="/projects" element={<div>Projects</div>} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

describe("SharedProject", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(localHostModule, "useLocalHost").mockReturnValue({
      local: false,
      authenticated: true,
      error: null,
    });
    vi.spyOn(hostStatements, "parseDescriptor").mockResolvedValue({
      id: HOST_ID,
      key: HOST_KEY,
    });
    vi.spyOn(hostPairing, "pairedHost").mockReturnValue(null);
    vi.spyOn(privateProjects, "list").mockRejectedValue(new Error("owner key required"));
    vi.spyOn(pairCode, "shareCode").mockResolvedValue(
      "cedar falcon meadow prism river velvet",
    );
    vi.spyOn(browserPub, "useBrowserPublication").mockReturnValue({
      key: {
        data: {
          kid: "kid-alex",
          publicRaw: new Uint8Array([1, 2, 3]),
        },
      },
      registration: { isFetched: true, data: true },
      publish: { mutate: vi.fn(), isPending: false },
    } as unknown as ReturnType<typeof browserPub.useBrowserPublication>);
  });

  it("asks 1-click confirmation for an unknown host, saves to sharedHosts, and shows 6-word code while waiting", async () => {
    const user = userEvent.setup();
    let savedHost: sharedHosts.SharedHost | null = null;
    vi.spyOn(sharedHosts, "sharedHost").mockImplementation(() => savedHost);
    const saveSpy = vi
      .spyOn(sharedHosts, "saveSharedHost")
      .mockImplementation(async () => {
        savedHost = {
          id: HOST_ID,
          key: HOST_KEY,
          label: "robert@acme.dev",
          ownerEmail: "robert@acme.dev",
          authMode: "browser-key",
          addedAt: 1,
        };
        return savedHost;
      });
    vi.spyOn(privateProjects, "listShared").mockResolvedValue([]);

    renderRoute(
      `/shared/project/${PROJECT_ID}#host=chd1.${HOST_KEY}&from=robert%40acme.dev&title=Q4%20Rollout`,
    );

    expect(
      await screen.findByTestId("shared-project-confirm"),
    ).toBeInTheDocument();
    expect(saveSpy).not.toHaveBeenCalled();

    await user.click(
      screen.getByRole("button", { name: "Connect to shared project" }),
    );

    await waitFor(() => {
      expect(saveSpy).toHaveBeenCalledWith(`chd1.${HOST_KEY}`, {
        ownerEmail: "robert@acme.dev",
        authMode: "browser-key",
      });
    });

    expect(await screen.findByTestId("shared-project-code")).toHaveTextContent(
      "cedar falcon meadow prism river velvet",
    );
  });

  it.each([false, true])(
    "opens the project link with the existing credential (owner: %s)",
    async (owner) => {
      vi.spyOn(sharedHosts, "sharedHost").mockReturnValue({
        id: HOST_ID,
        key: HOST_KEY,
        label: "robert@acme.dev",
        ownerEmail: "robert@acme.dev",
        authMode: "browser-key",
        addedAt: 1,
      });
      const project =
        {
          id: PROJECT_ID,
          name: "Q4 Rollout",
          description: "Deploy v0.91",
          color: "blue" as const,
          owner_email: null,
          session_count: 1,
          created_at: "2026-12-12T00:00:00Z",
          updated_at: "2026-12-12T00:00:00Z",
        };
      vi.spyOn(privateProjects, "listShared").mockResolvedValue(owner ? [] : [project]);
      if (owner) vi.mocked(privateProjects.list).mockResolvedValue([project]);
      vi.spyOn(hostControl, "privateRead").mockResolvedValue([
        {
          id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
          agent: "claude",
          cwd: "/repo/conversations",
          title: "Verify rollout checklist",
          messages: 4,
          last_activity: "2026-12-12T00:10:00Z",
          running: true,
          project_id: PROJECT_ID,
        },
        {
          id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
          agent: "claude",
          cwd: "/repo/other",
          title: "Unrelated session",
          messages: 2,
          last_activity: "2026-12-12T00:05:00Z",
          running: false,
          project_id: null,
        },
      ] as never);

      renderRoute(`/shared/project/${PROJECT_ID}?host=${HOST_ID}`);

      expect(await screen.findByTestId("shared-project-detail")).toHaveTextContent(
        "Q4 Rollout",
      );
      const link = await screen.findByRole("link", {
        name: /Verify rollout checklist/i,
      });
      expect(link).toHaveAttribute(
        "href",
        `/private/aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa?host=${HOST_ID}`,
      );
      expect(screen.queryByText("Unrelated session")).not.toBeInTheDocument();
    },
  );

  it("redirects straight to the owner private project page when the link belongs to your own paired host", async () => {
    vi.spyOn(hostPairing, "pairedHost").mockReturnValue({
      id: HOST_ID,
      key: HOST_KEY,
      label: "My MacBook",
    });
    vi.spyOn(hostPairing, "isPinned").mockReturnValue(true);

    renderRoute(`/shared/project/${PROJECT_ID}#host=chd1.${HOST_KEY}`);

    expect(await screen.findByTestId("own-project-route")).toBeInTheDocument();
  });

  it("renders an error alert instead of an empty state when loading project sessions fails", async () => {
    vi.spyOn(sharedHosts, "sharedHost").mockReturnValue({
      id: HOST_ID,
      key: HOST_KEY,
      label: "robert@acme.dev",
      ownerEmail: "robert@acme.dev",
      authMode: "browser-key",
      addedAt: 1,
    });
    vi.spyOn(privateProjects, "listShared").mockResolvedValue([
      {
        id: PROJECT_ID,
        name: "Q4 Rollout",
        description: "Deploy v0.91",
        color: "blue",
        owner_email: null,
        session_count: 1,
        created_at: "2026-12-12T00:00:00Z",
        updated_at: "2026-12-12T00:00:00Z",
      },
    ]);
    vi.spyOn(hostControl, "privateRead").mockRejectedValue(
      new Error("Host timed out"),
    );

    renderRoute(`/shared/project/${PROJECT_ID}?host=${HOST_ID}`);

    expect(
      await screen.findByTestId("shared-project-sessions-error"),
    ).toHaveTextContent(/Host timed out/i);
    expect(
      screen.queryByText(/No sessions in this project yet/i),
    ).not.toBeInTheDocument();
  });
});
