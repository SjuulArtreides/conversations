import { describe, it, expect, vi, beforeEach } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { ProjectShareDialog } from "./ProjectShareDialog";
import { api } from "@/lib/api";
import { hostControl, HostControlError } from "@/lib/hostControl";
import * as pairCode from "@/lib/pairCode";
import * as hostPairing from "@/lib/hostPairing";
import * as useAuthModule from "@/lib/useAuth";
import * as localHostModule from "@/lib/localHost";
import type { AccessCredential } from "@/lib/privateChannel";

vi.mock("@/lib/hostControl", async (original) => ({
  ...(await original<typeof import("@/lib/hostControl")>()),
  unlockAgain: vi.fn().mockResolvedValue(undefined),
}));

const HOST_ID = "host-alpha";
const PASSKEY_ID = "A".repeat(43);
const HOST_KEY = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE";
const PROJECT_ID = "11111111-1111-4111-8111-111111111111";

const OTHER_PROJECT_ID = "22222222-2222-4222-8222-222222222222";
let showProject: (projectId: string) => void = () => {};

function renderDialog(open = true) {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const tree = (projectId: string) => (
    <QueryClientProvider client={qc}>
      <ProjectShareDialog
        hostId={HOST_ID}
        projectId={projectId}
        projectName="Q4 Rollout"
        open={open}
        onOpenChange={vi.fn()}
      />
    </QueryClientProvider>
  );
  const view = render(tree(PROJECT_ID));
  showProject = (projectId) => view.rerender(tree(projectId));
  return view;
}

async function openTrust(listAfterTrust: AccessCredential[] = []) {
  const user = userEvent.setup();
  vi.spyOn(hostControl, "listAccess").mockResolvedValue([]);
  vi.spyOn(api, "userKeyDirectory").mockResolvedValue([
    {
      email: "alex@acme.dev",
      display_name: "Alex",
      keys: [
        {
          kid: "kid-alex-1",
          alg: "es256",
          public_key: "BPubKeyAlex==",
          label: "Chrome on macOS",
          created_at: "2026-12-12T00:00:00Z",
        },
      ],
    },
  ]);
  renderDialog();
  await user.type(await screen.findByLabelText("Add teammate"), "alex@acme.dev");
  await user.click(await screen.findByText("alex@acme.dev"));
  await screen.findByTestId("project-share-code-alex@acme.dev");
  await user.click(
    screen.getByRole("checkbox", {
      name: /confirm safety code for alex@acme\.dev/i,
    }),
  );
  // The first listing is already loaded; later ones show the host after the share.
  vi.spyOn(hostControl, "listAccess").mockResolvedValue(listAfterTrust);
  await user.click(screen.getByRole("button", { name: "Trust & allow" }));
  return user;
}


describe("ProjectShareDialog", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(useAuthModule, "useAuth").mockReturnValue({
      user: { email: "robert@acme.dev", display_name: "Robert" },
      isLoading: false,
      authEnabled: true,
      error: null,
      refetch: vi.fn(),
    } as unknown as ReturnType<typeof useAuthModule.useAuth>);
    vi.spyOn(localHostModule, "useLocalHost").mockReturnValue({
      local: false,
      authenticated: true,
      error: null,
    });
    vi.spyOn(hostPairing, "usePairedHosts").mockReturnValue({
      hosts: [
        {
          id: HOST_ID,
          key: HOST_KEY,
          label: "MacBook",
          addedAt: 1,
        },
      ],
      activeHostId: HOST_ID,
    } as unknown as ReturnType<typeof hostPairing.usePairedHosts>);
    vi.spyOn(pairCode, "shareCode").mockResolvedValue(
      "amber coral delta harbor lotus orbit",
    );
  });

  it("trusts a new colleague browser key with a 6-word safety code and project-scoped grant", async () => {
    const user = userEvent.setup();
    vi.spyOn(hostControl, "listAccess").mockResolvedValue([]);
    vi.spyOn(api, "userKeyDirectory").mockResolvedValue([
      {
        email: "alex@acme.dev",
        display_name: "Alex",
        keys: [
          {
            kid: "kid-alex-1",
            alg: "es256",
            public_key: "BPubKeyAlex==",
            label: "Chrome on macOS",
            created_at: "2026-12-12T00:00:00Z",
          },
        ],
      },
    ]);
    const trustSpy = vi
      .spyOn(hostControl, "trustPublishedBrowser")
      .mockResolvedValue({ kid: "kid-alex-1" });

    renderDialog();
    const input = await screen.findByLabelText("Add teammate");
    await user.type(input, "alex@acme.dev");
    const option = await screen.findByText("alex@acme.dev");
    await user.click(option);

    expect(
      await screen.findByTestId("project-share-code-alex@acme.dev"),
    ).toHaveTextContent("amber coral delta harbor lotus orbit");

    const trustBtn = screen.getByRole("button", { name: "Trust & allow" });
    expect(trustBtn).toBeDisabled();

    await user.click(screen.getByRole("button", { name: "Can type" }));
    await user.click(
      screen.getByRole("checkbox", {
        name: /confirm safety code for alex@acme\.dev/i,
      }),
    );
    expect(trustBtn).toBeEnabled();
    await user.click(trustBtn);

    await waitFor(() => {
      expect(trustSpy).toHaveBeenCalledWith(HOST_ID, {
        kid: "kid-alex-1",
        public_key: "BPubKeyAlex==",
        label: "alex@acme.dev",
        grants: [
          `history.read:project:${PROJECT_ID}`,
          `session.write:project:${PROJECT_ID}`,
        ],
        kind: "agent",
        compared: true,
      });
    });
  });

  describe("when the host cannot approve browsers remotely", () => {
    it("names the passkey, shows the command and retries", async () => {
      const trust = vi
        .spyOn(hostControl, "trustPublishedBrowser")
        .mockRejectedValueOnce(
          new HostControlError("refused", "refused", {
            label: "Robert's laptop",
            credId: PASSKEY_ID,
          }),
        )
        .mockResolvedValue({ kid: "kid-alex-1" });
      const user = await openTrust();

      expect(
        await screen.findByText(
          "Your passkey 'Robert's laptop' can't approve browsers remotely yet.",
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText(`conversations passkey allow-remote-approval ${PASSKEY_ID}`),
      ).toBeInTheDocument();
      expect(
        screen.getByText(
          "Turn on remote approvals for it on the laptop running this host, then try again. Either:",
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText(
          "Open Host access there and choose Turn on remote approvals for 'Robert's laptop'",
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText("Or run this command on that laptop:"),
      ).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Copy command" })).toBeInTheDocument();

      await user.click(screen.getByRole("button", { name: "Try again" }));
      await waitFor(() => expect(trust).toHaveBeenCalledTimes(2));
      await waitFor(() =>
        expect(screen.queryByText(/can't approve browsers remotely/)).not.toBeInTheDocument(),
      );
    });

    it("explains a host with no approver passkey and offers no command", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        new HostControlError(
          "No passkey on this host can approve browsers from other machines yet.",
          "refused",
          { label: "", credId: "", noPasskey: true },
        ),
      );
      await openTrust();

      expect(
        await screen.findByText(
          "No passkey on this host can approve browsers from other machines yet.",
        ),
      ).toBeInTheDocument();
      expect(screen.getByText(/choose Add a\s+device to add a passkey/)).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Copy command" })).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "Open Host access on my laptop" }),
      ).toBeInTheDocument();
    });

    it("asks the host to open Host access on the laptop", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        new HostControlError("refused", "refused", {
          label: "laptop",
          credId: PASSKEY_ID,
        }),
      );
      const open = vi.spyOn(hostControl, "openHostAccess").mockResolvedValue("opened");
      const user = await openTrust();

      await user.click(
        await screen.findByRole("button", { name: "Open Host access on my laptop" }),
      );
      expect(open).toHaveBeenCalledWith(HOST_ID, PASSKEY_ID);
      expect(
        await screen.findByText(
          "Check the laptop running this host: a Host access tab just opened.",
        ),
      ).toBeInTheDocument();
    });

    it("still shows other refusals as plain errors", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        new HostControlError("The host refused this: nope.", "refused"),
      );
      await openTrust();

      expect(await screen.findByText("The host refused this: nope.")).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Copy command" })).not.toBeInTheDocument();
    });
  });

  describe("when the key is already trusted on the host", () => {
    const existing = (
      label: string,
      hasGrants: boolean,
      kind = "agent",
      canAdd = true,
    ) =>
      new HostControlError("refused", "refused", undefined, {
        label,
        kind,
        hasGrants,
        canAdd,
      });
    const credential = {
      kid: "kid-alex-1",
      label: "alex@acme.dev",
      alg: "es256",
      kind: "agent",
      revoked: false,
      grants: [
        { cap: "history.read", session: `project:${PROJECT_ID}` },
      ],
    };

    it("says the person already has access and lists them", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        existing("alex@acme.dev", true),
      );
      await openTrust([credential]);

      expect(
        await screen.findByText(
          "alex@acme.dev already has access to this project (private read).",
        ),
      ).toBeInTheDocument();
      const list = await screen.findByTestId("project-access-list");
      expect(list).toHaveTextContent("alex@acme.dev");
    });

    it("offers one click to give project access to the existing key", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        existing("alex@acme.dev", false),
      );
      const add = vi.spyOn(hostControl, "addProjectGrant").mockResolvedValue(undefined);
      const user = await openTrust();

      expect(
        await screen.findByText(
          "alex@acme.dev's browser is already trusted on your host as 'alex@acme.dev'.",
        ),
      ).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: "Give project access" }));
      await waitFor(() =>
        expect(add).toHaveBeenCalledWith(
          PROJECT_ID,
          "kid-alex-1",
          ["history.read"],
          HOST_ID,
        ),
      );
      expect(
        await screen.findByText(/Project shared \(private read on all sessions/),
      ).toBeInTheDocument();
    });

    it("keeps the notice with a Sharing… button until the grant settles", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        existing("alex@acme.dev", false),
      );
      let finish: () => void = () => {};
      vi.spyOn(hostControl, "addProjectGrant").mockImplementation(
        () => new Promise<void>((resolve) => (finish = resolve)),
      );
      const user = await openTrust();
      await user.click(
        await screen.findByRole("button", { name: "Give project access" }),
      );
      expect(await screen.findByRole("button", { name: "Sharing…" })).toBeDisabled();
      await act(async () => finish());
      await waitFor(() =>
        expect(screen.queryByText(/already trusted on your host/)).not.toBeInTheDocument(),
      );
    });

    it("does not offer one-click when the key was approved for less, and says why", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        existing("alex@acme.dev", false, "agent", false),
      );
      await openTrust();
      expect(
        await screen.findByText(/approved for less access on your host/),
      ).toBeInTheDocument();
      expect(
        screen.queryByRole("button", { name: "Give project access" }),
      ).not.toBeInTheDocument();
    });

    it("shows nothing for the new project when a refusal lands after switching projects", async () => {
      let refuse: (error: unknown) => void = () => {};
      vi.spyOn(hostControl, "trustPublishedBrowser").mockImplementation(
        () => new Promise((_, reject) => (refuse = reject)),
      );
      const add = vi.spyOn(hostControl, "addProjectGrant").mockResolvedValue(undefined);
      await openTrust();
      showProject(OTHER_PROJECT_ID);
      await act(async () => refuse(existing("alex@acme.dev", false)));
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(screen.queryByText(/already trusted on your host/)).not.toBeInTheDocument();
      expect(
        screen.queryByRole("button", { name: "Give project access" }),
      ).not.toBeInTheDocument();
      expect(add).not.toHaveBeenCalled();
    });

    it("never offers the one-click when the existing label names someone else", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        existing("sjuul@acme.dev: Chrome", false),
      );
      await openTrust();

      expect(
        await screen.findByText(
          /alex@acme\.dev's browser is already trusted on your host as 'sjuul@acme\.dev: Chrome'\. That name doesn't include their email/,
        ),
      ).toBeInTheDocument();
      expect(
        screen.getByText(/Check the 6 words with them\. If they match, remove 'sjuul@acme\.dev: Chrome' in Host access/),
      ).toBeInTheDocument();
      expect(
        screen.getByRole("button", { name: "Open Host access on my laptop" }),
      ).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
      // The page that opens brings that exact credential into view.
      const open = vi.spyOn(hostControl, "openHostAccess").mockResolvedValue("opened");
      await userEvent.click(
        screen.getByRole("button", { name: "Open Host access on my laptop" }),
      );
      expect(open).toHaveBeenCalledWith(HOST_ID, "kid-alex-1");
      expect(
        screen.queryByRole("button", { name: "Give project access" }),
      ).not.toBeInTheDocument();
    });

    it("shows the notice and lists the person right after a successful share", async () => {
      vi.spyOn(hostControl, "trustPublishedBrowser").mockResolvedValue({
        kid: "kid-alex-1",
      });
      await openTrust([credential]);
      expect(
        await screen.findByText(/Trusted alex@acme\.dev and shared this project/),
      ).toBeInTheDocument();
      expect(await screen.findByTestId("project-access-list")).toHaveTextContent(
        "alex@acme.dev",
      );
    });
  });

  it("shares in 1 click for an already-trusted teammate and toggles read/write/remove", async () => {
    const user = userEvent.setup();
    const listSpy = vi
      .spyOn(hostControl, "listAccess")
      .mockResolvedValueOnce([
        {
          kid: "kid-alex-1",
          label: "alex@acme.dev",
          alg: "es256",
          kind: "agent",
          revoked: false,
          grants: [],
        },
      ])
      .mockResolvedValue([
        {
          kid: "kid-alex-1",
          label: "alex@acme.dev",
          alg: "es256",
          kind: "agent",
          revoked: false,
          grants: [{ cap: "history.read", session: `project:${PROJECT_ID}` }],
        },
      ]);
    vi.spyOn(api, "userKeyDirectory").mockResolvedValue([]);
    const addSpy = vi
      .spyOn(hostControl, "addProjectGrant")
      .mockResolvedValue(undefined);
    const removeSpy = vi
      .spyOn(hostControl, "removeProjectGrant")
      .mockResolvedValue(undefined);

    renderDialog();
    const input = await screen.findByLabelText("Add teammate");
    await user.type(input, "alex@acme.dev");
    await user.click(await screen.findByText("alex@acme.dev"));

    expect(
      await screen.findByText("Already trusted on this host"),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Allow" }));

    await waitFor(() => {
      expect(addSpy).toHaveBeenCalledWith(
        PROJECT_ID,
        "kid-alex-1",
        ["history.read"],
        HOST_ID,
      );
    });

    const accessList = await screen.findByTestId("project-access-list");
    expect(accessList).toHaveTextContent("alex@acme.dev");
    await user.click(screen.getByRole("button", { name: "Can type" }));
    await waitFor(() => {
      expect(addSpy).toHaveBeenCalledWith(
        PROJECT_ID,
        "kid-alex-1",
        ["session.write"],
        HOST_ID,
      );
    });

    listSpy.mockResolvedValueOnce([
      {
        kid: "kid-alex-1",
        label: "alex@acme.dev",
        alg: "es256",
        kind: "agent",
        revoked: false,
        grants: [],
      },
    ]);
    await user.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() => {
      expect(removeSpy).toHaveBeenCalledWith(
        PROJECT_ID,
        "kid-alex-1",
        ["history.read"],
        HOST_ID,
      );
    });
  });

  it("does not alias another teammate's trusted credential when the directory returns their kid", async () => {
    const user = userEvent.setup();
    vi.spyOn(hostControl, "listAccess").mockResolvedValue([
      {
        kid: "kid-alice-1",
        label: "alice@acme.dev",
        alg: "es256",
        kind: "agent",
        revoked: false,
        grants: [],
      },
    ]);
    vi.spyOn(api, "userKeyDirectory").mockResolvedValue([
      {
        email: "bob@acme.dev",
        display_name: "Bob",
        keys: [
          {
            kid: "kid-alice-1",
            alg: "es256",
            public_key: "BPubKeyAlice==",
            label: "Spoofed",
            created_at: "2026-12-12T00:00:00Z",
          },
        ],
      },
    ]);

    renderDialog();
    const input = await screen.findByLabelText("Add teammate");
    await user.type(input, "bob@acme.dev");
    await user.click(await screen.findByText("bob@acme.dev"));

    expect(
      await screen.findByText(
        /bob@acme\.dev's browser is already trusted on your host as 'alice@acme\.dev'/,
      ),
    ).toBeInTheDocument();
    expect(
      screen.getByText("Already trusted on your host as 'alice@acme.dev'"),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("First time sharing with this browser"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText("Already trusted on this host"),
    ).not.toBeInTheDocument();
  });

  it("copies a /shared/project/:id share link with host descriptor fragment", async () => {
    const user = userEvent.setup();
    vi.spyOn(hostControl, "listAccess").mockResolvedValue([]);
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    renderDialog();
    await user.click(
      await screen.findByRole("button", { name: "Copy share link" }),
    );

    expect(writeText).toHaveBeenCalledTimes(1);
    const copied = writeText.mock.calls[0][0] as string;
    expect(copied).toContain(`/shared/project/${PROJECT_ID}#`);
    expect(copied).toContain(`host=chd1.${HOST_KEY}`);
    expect(copied).toContain("from=robert%40acme.dev");
  });

  it("scopes safety-code confirmation per email so confirming Alice never confirms Bob for the same directory key", async () => {
    const user = userEvent.setup();
    vi.spyOn(hostControl, "listAccess").mockResolvedValue([]);
    vi.spyOn(api, "userKeyDirectory").mockImplementation(async (q) => {
      const email = q.toLowerCase();
      if (email.includes("alice")) {
        return [
          {
            email: "alice@acme.dev",
            display_name: "Alice",
            keys: [
              {
                kid: "kid-shared-collision",
                alg: "es256",
                public_key: "BPubKeyShared==",
                label: "Chrome",
                created_at: "2026-12-12T00:00:00Z",
              },
            ],
          },
        ];
      }
      if (email.includes("bob")) {
        return [
          {
            email: "bob@acme.dev",
            display_name: "Bob",
            keys: [
              {
                kid: "kid-shared-collision",
                alg: "es256",
                public_key: "BPubKeyShared==",
                label: "Chrome",
                created_at: "2026-12-12T00:00:00Z",
              },
            ],
          },
        ];
      }
      return [];
    });

    renderDialog();
    const input = await screen.findByLabelText("Add teammate");
    await user.type(input, "alice@acme.dev");
    await user.click(await screen.findByText("alice@acme.dev"));
    const aliceCheck = await screen.findByRole("checkbox", {
      name: /confirm safety code for alice@acme\.dev/i,
    });
    await user.click(aliceCheck);
    expect(aliceCheck).toBeChecked();

    await user.type(input, "bob@acme.dev");
    await user.click(await screen.findByText("bob@acme.dev"));
    const bobCheck = await screen.findByRole("checkbox", {
      name: /confirm safety code for bob@acme\.dev/i,
    });
    expect(bobCheck).not.toBeChecked();
  });

  it("shows an error alert instead of 'Only you' when access lookup fails", async () => {
    vi.spyOn(hostControl, "listAccess").mockRejectedValue(
      new Error("Unlock required"),
    );

    renderDialog();
    expect(
      await screen.findByText(/Could not check who currently has access/i),
    ).toBeInTheDocument();
    expect(
      screen.queryByText(/Only you can view this project right now/i),
    ).not.toBeInTheDocument();
  });

  it("approves a teammate's published Ed25519 machine agent key strictly as MCP read-only", async () => {
    const user = userEvent.setup();
    vi.spyOn(hostControl, "listAccess").mockResolvedValue([
      {
        kid: "kid-existing-agent",
        label: "carol@acme.dev: Carol Mac (agent)",
        alg: "ed25519",
        kind: "agent",
        revoked: false,
        grants: [{ cap: "history.read", session: `project:${PROJECT_ID}` }],
      },
    ]);
    vi.spyOn(api, "userKeyDirectory").mockResolvedValue([
      {
        email: "bob@acme.dev",
        display_name: "Bob",
        keys: [
          {
            kid: "kid-bob-agent",
            alg: "ed25519",
            public_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            label: "Bob MacBook (agent)",
            created_at: "2026-12-12T00:00:00Z",
          },
        ],
      },
    ]);
    const trustSpy = vi
      .spyOn(hostControl, "trustPublishedBrowser")
      .mockResolvedValue({ kid: "kid-bob-agent" });

    renderDialog();

    // Existing ed25519 agent credential shows MCP read-only badge with no Can type toggle.
    const accessList = await screen.findByTestId("project-access-list");
    expect(accessList).toHaveTextContent("carol@acme.dev: Carol Mac (agent)");
    expect(accessList).toHaveTextContent("MCP agent · Read-only");
    expect(screen.queryByRole("button", { name: "Can type" })).not.toBeInTheDocument();

    // Look up Bob and approve his published ed25519 machine agent key.
    const input = await screen.findByLabelText("Add teammate");
    await user.type(input, "bob@acme.dev");
    await user.click(await screen.findByText("bob@acme.dev"));

    await screen.findByTestId("project-share-code-bob@acme.dev");
    expect(screen.queryByRole("button", { name: "Can type" })).not.toBeInTheDocument();

    await user.click(
      await screen.findByRole("checkbox", {
        name: /confirm safety code for bob@acme\.dev/i,
      }),
    );
    await user.click(screen.getByRole("button", { name: "Trust & allow" }));

    await waitFor(() => {
      expect(trustSpy).toHaveBeenCalledWith(HOST_ID, {
        kid: "kid-bob-agent",
        public_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        label: "bob@acme.dev",
        grants: [`history.read:project:${PROJECT_ID}`],
        kind: "agent",
        alg: "ed25519",
        compared: true,
      });
    });
  });
});
