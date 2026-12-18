import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { ProjectShareDialog } from "./ProjectShareDialog";
import { api } from "@/lib/api";
import type { AccessCredential } from "@/lib/privateChannel";
import { hostControl, HostControlError } from "@/lib/hostControl";
import * as pairCode from "@/lib/pairCode";
import * as hostPairing from "@/lib/hostPairing";
import * as useAuthModule from "@/lib/useAuth";
import * as localHostModule from "@/lib/localHost";

const HOST_ID = "host-alpha";
const HOST_KEY = "QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE";
const PROJECT_ID = "11111111-1111-4111-8111-111111111111";
const ALEX_KEY = "BAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const ALEX_KID = "taPq3iOv_j8YnZbhoTGKE_gTOpxk3V2LtkgsmuKUQxE";
const ALICE_KEY = "BAICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=";
const ALICE_KID = "9dtWKTUrDrLnOdh92g82oBLFkxWvONa2Z6l1TCCe1FU";
const SHARED_KEY = "BAMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=";
const SHARED_KID = "LYK_1GqSqE5Ba-HdwV9Cc_RPSYpgEBlioffFtvtAYJY";
const BOB_KEY = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const BOB_KID = "Zmh6rfhivXdsj8GLjp-OIAiXFIVu4jOzkCpZHQ1fKSU";

function renderDialog(open = true) {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={qc}>
      <ProjectShareDialog
        hostId={HOST_ID}
        projectId={PROJECT_ID}
        projectName="Q4 Rollout"
        open={open}
        onOpenChange={vi.fn()}
      />
    </QueryClientProvider>,
  );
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
            kid: ALEX_KID,
            alg: "es256",
            public_key: ALEX_KEY,
            label: "Chrome on macOS",
            created_at: "2026-12-12T00:00:00Z",
          },
        ],
      },
    ]);
    const trustSpy = vi
      .spyOn(hostControl, "trustPublishedBrowser")
      .mockResolvedValue({ kid: ALEX_KID });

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
        kid: ALEX_KID,
        public_key: ALEX_KEY,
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

  describe("a published key already enrolled as an owner", () => {
    const credential: AccessCredential = {
      kid: ALEX_KID,
      label: "alex@acme.dev: Chrome on macOS",
      alg: "es256",
      kind: "owner",
      revoked: false,
      grants: [{ cap: "history.read", session: `project:${PROJECT_ID}` }],
    };

    beforeEach(() => {
      vi.spyOn(api, "userKeyDirectory").mockResolvedValue([
        {
          email: "alex@acme.dev",
          display_name: "Alex",
          keys: [
            {
              kid: credential.kid,
              alg: "es256",
              public_key: ALEX_KEY,
              label: "Chrome on macOS",
              created_at: "2026-12-12T00:00:00Z",
            },
          ],
        },
      ]);
    });

    it("shows existing host-wide access without enrolling or granting again", async () => {
      vi.spyOn(hostControl, "listAccess").mockResolvedValue([
        {
          ...credential,
          grants: [
            { cap: "history.read", session: "*" },
            { cap: "session.write", session: "*" },
          ],
        },
      ]);
      const trust = vi.spyOn(hostControl, "trustPublishedBrowser");
      const grant = vi.spyOn(hostControl, "addProjectGrant");
      const user = userEvent.setup();

      renderDialog();
      await user.type(await screen.findByLabelText("Add teammate"), "alex");
      await user.click(await screen.findByText("alex@acme.dev"));

      expect(await screen.findByRole("status")).toHaveTextContent(
        "This browser already has host-wide read and typing access, including this project.",
      );
      expect(screen.queryByRole("button", { name: "Trust & allow" })).toBeNull();
      expect(trust).not.toHaveBeenCalled();
      expect(grant).not.toHaveBeenCalled();
    });

    it("ignores a directory fingerprint that does not match the published key", async () => {
      vi.spyOn(hostControl, "listAccess").mockResolvedValue([credential]);
      vi.mocked(api.userKeyDirectory).mockResolvedValue([
        {
          email: "alex@acme.dev",
          display_name: "Alex",
          keys: [
            {
              kid: credential.kid,
              alg: "es256",
              public_key: ALICE_KEY,
              label: "Chrome on macOS",
              created_at: "2026-12-12T00:00:00Z",
            },
          ],
        },
      ]);
      const user = userEvent.setup();

      renderDialog();
      await user.type(await screen.findByLabelText("Add teammate"), "alex");
      await user.click(await screen.findByText("alex@acme.dev"));

      expect(await screen.findByText(/hasn’t enabled private sharing/)).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /^(Trust & )?Allow$/i })).toBeNull();
    });

    it.each([null, "failed", "refused"] as const)(
      "adds only the missing project grants (enrollment response: %s)",
      async (enrollmentFailure) => {
        const raced = enrollmentFailure !== null;
        const enrolled = raced
          ? { ...credential, grants: [{ cap: "history.read", session: "*" }] }
          : credential;
        const list = vi.spyOn(hostControl, "listAccess").mockResolvedValue([
          enrolled,
        ]);
        if (raced) list.mockResolvedValueOnce([]);
        const remove = vi.spyOn(hostControl, "removeProjectGrant").mockResolvedValue(undefined);
        const trust = vi
          .spyOn(hostControl, "trustPublishedBrowser")
          .mockRejectedValue(
            enrollmentFailure === "refused"
              ? new HostControlError(
                  "That browser is already trusted on your host.",
                  "refused",
                )
              : new HostControlError(
                  "The host could not complete the request.",
                  "failed",
                ),
          );
        const grant = vi.spyOn(hostControl, "addProjectGrant").mockImplementation(
          async () => {
            list.mockResolvedValue([
              {
                ...credential,
                grants: [
                  ...enrolled.grants,
                  ...(raced ? [{ cap: "history.read", session: `project:${PROJECT_ID}` }] : []),
                  { cap: "session.write", session: `project:${PROJECT_ID}` },
                ],
              },
            ]);
          },
        );
        const user = userEvent.setup();

        renderDialog();
        await user.type(await screen.findByLabelText("Add teammate"), "alex");
        await user.click(await screen.findByText("alex@acme.dev"));
        const allow = screen.getByRole("button", {
          name: raced ? "Trust & allow" : "Allow",
        });
        expect(allow).toBeDisabled();
        await user.click(
          within(screen.getByTestId("project-share-draft-list")).getByRole(
            "button",
            { name: "Can type" },
          ),
        );
        await user.click(
          screen.getByRole("checkbox", {
            name: /confirm safety code for alex@acme\.dev/i,
          }),
        );
        await user.click(allow);

        expect(await screen.findByTestId("project-access-list")).toHaveTextContent(
          credential.label,
        );
        expect(grant).toHaveBeenCalledExactlyOnceWith(
          PROJECT_ID,
          credential.kid,
          raced ? ["history.read", "session.write"] : ["session.write"],
          HOST_ID,
        );
        expect(trust).toHaveBeenCalledTimes(raced ? 1 : 0);
        expect(screen.queryByRole("alert")).toBeNull();

        if (raced) {
          await user.click(screen.getByRole("button", { name: "Remove project typing" }));
          expect(remove).toHaveBeenCalledExactlyOnceWith(
            PROJECT_ID,
            credential.kid,
            ["session.write"],
            HOST_ID,
          );
        }
      },
    );

    it("keeps a permission refusal when a fresh host lookup finds no enrolled key", async () => {
      const access = vi.spyOn(hostControl, "listAccess").mockResolvedValue([]);
      vi.spyOn(hostControl, "trustPublishedBrowser").mockRejectedValue(
        new HostControlError("Remote approval is off.", "refused"),
      );
      const grant = vi.spyOn(hostControl, "addProjectGrant");
      const user = userEvent.setup();

      renderDialog();
      await user.type(await screen.findByLabelText("Add teammate"), "alex");
      await user.click(await screen.findByText("alex@acme.dev"));
      await screen.findByTestId("project-share-code-alex@acme.dev");
      await user.click(
        screen.getByRole("checkbox", {
          name: /confirm safety code for alex@acme\.dev/i,
        }),
      );
      await user.click(screen.getByRole("button", { name: "Trust & allow" }));

      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Remote approval is off.",
      );
      expect(access).toHaveBeenCalledTimes(2);
      expect(grant).not.toHaveBeenCalled();
    });
  });

  it("shares in 1 click for an already-trusted teammate and toggles read/write/remove", async () => {
    const user = userEvent.setup();
    const listSpy = vi
      .spyOn(hostControl, "listAccess")
      .mockResolvedValueOnce([
        {
          kid: ALEX_KID,
          label: "alex@acme.dev",
          alg: "es256",
          kind: "agent",
          revoked: false,
          grants: [],
        },
      ])
      .mockResolvedValue([
        {
          kid: ALEX_KID,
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
        ALEX_KID,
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
        ALEX_KID,
        ["session.write"],
        HOST_ID,
      );
    });

    listSpy.mockResolvedValueOnce([
      {
        kid: ALEX_KID,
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
        ALEX_KID,
        ["history.read"],
        HOST_ID,
      );
    });
  });

  it("does not alias another teammate's trusted credential when the directory returns their kid", async () => {
    const user = userEvent.setup();
    vi.spyOn(hostControl, "listAccess").mockResolvedValue([
      {
        kid: ALICE_KID,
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
            kid: ALICE_KID,
            alg: "es256",
            public_key: ALICE_KEY,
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
      await screen.findByText(/already trusted under alice@acme\.dev/i),
    ).toBeInTheDocument();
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
                kid: SHARED_KID,
                alg: "es256",
                public_key: SHARED_KEY,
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
                kid: SHARED_KID,
                alg: "es256",
                public_key: SHARED_KEY,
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

  it("shows an error alert instead of an empty access list when lookup fails", async () => {
    vi.spyOn(hostControl, "listAccess").mockRejectedValue(
      new Error("Unlock required"),
    );

    renderDialog();
    expect(
      await screen.findByText(/Could not check who currently has access/i),
    ).toBeInTheDocument();
    expect(
      screen.queryByText(/No project-specific grants yet/i),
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
            kid: BOB_KID,
            alg: "ed25519",
            public_key: BOB_KEY,
            label: "Bob MacBook (agent)",
            created_at: "2026-12-12T00:00:00Z",
          },
        ],
      },
    ]);
    const trustSpy = vi
      .spyOn(hostControl, "trustPublishedBrowser")
      .mockResolvedValue({ kid: BOB_KID });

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
        kid: BOB_KID,
        public_key: BOB_KEY,
        label: "bob@acme.dev",
        grants: [`history.read:project:${PROJECT_ID}`],
        kind: "agent",
        alg: "ed25519",
        compared: true,
      });
    });
  });
});
