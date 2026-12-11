import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithProviders } from "@/test/utils";
import { HostLink, parseHostLink } from "./HostLink";
import { activeHost, pairHost, unpairHost } from "@/lib/hostPairing";
import { fromBase64Url, toBase64Url } from "@/lib/hostAuth";
import { useLocalHost } from "@/lib/localHost";
import fixture from "@/lib/fixtures/host_statements.json";

vi.mock("@/lib/localHost", async (original) => ({
  ...(await original<typeof import("@/lib/localHost")>()),
  useLocalHost: vi.fn(),
}));

const control = vi.hoisted(() => ({
  finishEnrollment: vi.fn(),
  unlockHost: vi.fn(),
  closePrivateChannels: vi.fn(),
  passkeyVouch: vi.fn(),
}));
vi.mock("@/lib/hostControl", () => control);

import { creationOptions } from "@/lib/passkey";

/** Legacy `/host-link` invite link builder used to verify HostLink keeps
 * handling in-flight passkey invitation links safely after Share moved to
 * browser-key trust. */
function inviteMessage(title: string, link: string, inviter?: string): string {
  const url = new URL(link);
  const fragment = new URLSearchParams(url.hash.slice(1));
  const options = JSON.parse(
    new TextDecoder().decode(fromBase64Url(fragment.get("options") ?? "")),
  );
  const rp = options?.publicKey?.rp?.id;
  if (typeof rp !== "string" || !rp) {
    throw new Error(
      "The host returned an invitation without a passkey relying party.",
    );
  }
  if (url.hostname !== rp && !url.hostname.endsWith(`.${rp}`)) {
    throw new Error(
      `The host uses passkey RP ID ${rp} for an invitation on ${url.hostname}. Update the host and make sure it is connected to this server, then create a fresh invitation.`,
    );
  }
  fragment.set("kind", "invite");
  fragment.set("session", title);
  if (inviter) fragment.set("inviter", inviter);
  url.hash = fragment.toString();
  return `I'd like to let you type into my Conversations session "${title}". Open this link and create a passkey when it asks. I'll then confirm with you that the key is really yours before I trust it.\n\n${url.href}`;
}

const HOST = fixture.host.id;
const DESC = fixture.host.descriptor;
const CHALLENGE = "ab".repeat(16);
const options = { publicKey: { challenge: "AQID" } };
const hash = `#desc=${DESC}&challenge=${CHALLENGE}&options=${toBase64Url(
  new TextEncoder().encode(JSON.stringify(options)),
)}`;

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(useLocalHost).mockReturnValue({
    local: false,
    authenticated: false,
    error: null,
  });
  const active = activeHost();
  if (active) unpairHost(active.id);
  window.location.hash = "";
});

describe("parseHostLink", () => {
  it("accepts the link the host prints, deriving the id from the key, and rejects anything malformed", async () => {
    expect(await parseHostLink(hash)).toEqual({
      host: { id: HOST, key: DESC.slice(5) },
      descriptor: DESC,
      challenge: CHALLENGE,
      options,
    });
    for (const bad of [
      "",
      `#desc=short&challenge=${CHALLENGE}&options=e30`,
      `#desc=${DESC}&challenge=nothex&options=e30`,
      `#desc=${DESC}&challenge=${CHALLENGE}&options=!!!`,
    ]) {
      expect(await parseHostLink(bad)).toBeNull();
    }
  });
});

describe("HostLink", () => {
  it("keeps local owner cookies out of hosted enrollment", async () => {
    vi.mocked(useLocalHost).mockReturnValue({
      local: true,
      authenticated: true,
      error: null,
    });
    window.location.hash = hash;
    renderWithProviders(<HostLink />);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "hosted Conversations server",
    );
    expect(
      screen.queryByRole("button", { name: "Create passkey" }),
    ).not.toBeInTheDocument();
    expect(control.finishEnrollment).not.toHaveBeenCalled();
  });

  it("explains an invalid link", async () => {
    renderWithProviders(<HostLink />);
    expect(await screen.findByTestId("host-link-invalid")).toBeInTheDocument();
  });

  it("needs the user to confirm the host, then says approval still happens on the host", async () => {
    window.location.hash = hash;
    control.finishEnrollment.mockResolvedValue("cred-id-123");
    const user = userEvent.setup();
    renderWithProviders(<HostLink />);
    expect(await screen.findByTestId("link-host-id")).toHaveTextContent(HOST);
    const button = await screen.findByRole("button", {
      name: "Create passkey",
    });
    expect(screen.getByText(/your laptop started this request/i)).toBeVisible();
    expect(screen.getByRole("checkbox")).toHaveAccessibleName(/my own laptop/i);
    expect(button).toBeDisabled();
    await user.click(screen.getByRole("checkbox"));
    await user.click(button);
    await waitFor(() =>
      expect(control.finishEnrollment).toHaveBeenCalledWith(
        { id: HOST, key: DESC.slice(5) },
        CHALLENGE,
        options,
        undefined,
      ),
    );
    const done = await screen.findByTestId("host-link-done");
    expect(done).toHaveTextContent(/not trusted yet/i);
    expect(done).toHaveTextContent(/approve.*laptop/i);
    expect(done).not.toHaveTextContent("passkey approve");
    expect(screen.getByRole("button", { name: /continue/i })).toBeEnabled();
    expect(screen.getByLabelText("Device verification code")).toHaveTextContent(
      "cred-id-123".slice(-12),
    );
    expect(control.unlockHost).not.toHaveBeenCalled();
    expect(activeHost()?.id).toBe(HOST);
  });

  it("keeps an existing browser-key connection if the new passkey is not approved", async () => {
    await pairHost(DESC, "Laptop", "browser-key");
    window.location.hash = hash;
    control.finishEnrollment.mockResolvedValue("cred-id-123");
    control.unlockHost.mockRejectedValue(new Error("Waiting for approval"));
    const user = userEvent.setup();
    renderWithProviders(<HostLink />);
    await user.click(
      await screen.findByRole("button", { name: "Create passkey" }),
    );
    await user.click(await screen.findByRole("button", { name: /continue/i }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Waiting for approval",
    );
    expect(activeHost()?.authMode).toBe("browser-key");
    expect(control.closePrivateChannels).not.toHaveBeenCalled();
  });

  it.each([false, true])(
    "binds the vouch to the captured host (mismatched key: %s)",
    async (mismatch) => {
      const { pairHost, activeHost } = await import("@/lib/hostPairing");
      const { makeTestHost } = await import("@/lib/testHost");
      // The colleague's OWN host is paired and active; the invite link names a
      // different host (the session owner's).
      const own = await makeTestHost();
      await pairHost(own.descriptor, "alice-laptop");
      window.location.hash = hash;
      const vouch = {
        statement: { p: "cGF5bG9hZA", s: "c2ln" },
        host_key: mismatch ? DESC.slice(5) : own.key,
      };
      control.passkeyVouch.mockResolvedValue(vouch);
      // The real finishEnrollment applies the vouch factory AFTER the passkey
      // exists and submits the result; the mock mirrors that contract.
      control.finishEnrollment.mockImplementation(
        async (
          _host: unknown,
          _c: unknown,
          _o: unknown,
          vouchFor?: unknown,
        ) => {
          const proof = await (vouchFor as (id: string) => Promise<unknown>)(
            "cred-id-456",
          );
          expect(proof).toBe(vouch);
          return "cred-id-456";
        },
      );
      const user = userEvent.setup();
      renderWithProviders(<HostLink />);
      expect(await screen.findByTestId("link-host-id")).toHaveTextContent(HOST);
      await user.click(screen.getByRole("checkbox"));
      await user.click(
        await screen.findByRole("button", { name: "Create passkey" }),
      );
      // Her own host vouches for the ceremony on the owner's host — binding
      // the passkey id her authenticator produced — before anything is
      // submitted.
      await waitFor(() =>
        expect(control.passkeyVouch).toHaveBeenCalledWith(
          HOST,
          CHALLENGE,
          expect.any(String),
          own.id,
        ),
      );
      if (mismatch) {
        expect(await screen.findByRole("alert")).toHaveTextContent(
          "different host",
        );
        expect(screen.queryByTestId("host-link-done")).not.toBeInTheDocument();
        unpairHost(own.id);
        return;
      }
      // Her side shows the pairwise code derived from both host keys.
      const code = await screen.findByTestId("pair-code");
      expect(code).toHaveTextContent(/ /);
      expect(activeHost()?.id).toBe(HOST);
      // Leave the pairing store clean for later tests.
      unpairHost(HOST);
      unpairHost(own.id);
    },
  );

  it("shows a cancelled or refused registration without pairing anything", async () => {
    window.location.hash = hash;
    control.finishEnrollment.mockRejectedValue(
      new Error("The passkey prompt was cancelled."),
    );
    const user = userEvent.setup();
    renderWithProviders(<HostLink />);
    await user.click(await screen.findByRole("checkbox"));
    await user.click(screen.getByRole("button", { name: "Create passkey" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/cancelled/);
    expect(activeHost()).toBeNull();
  });

  it("shows no approval command when the host's completion does not match", async () => {
    window.location.hash = hash;
    control.finishEnrollment.mockRejectedValue(
      new Error(
        "The host's answer does not match what was requested (registration).",
      ),
    );
    const user = userEvent.setup();
    renderWithProviders(<HostLink />);
    await user.click(await screen.findByRole("checkbox"));
    await user.click(screen.getByRole("button", { name: "Create passkey" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /does not match/,
    );
    expect(screen.queryByTestId("host-link-done")).toBeNull();
    expect(activeHost()).toBeNull();
  });
});

describe("Invite to type", () => {
  const origin = "https://conversations.kubemaster.com";
  function hostLink(rp: string) {
    const options = {
      publicKey: {
        rp: { id: rp, name: "Conversations" },
        user: { id: "AQID" },
        challenge: "BAUG",
      },
    };
    return (
      origin +
      hash.replace(
        /options=.*/,
        "options=" +
          toBase64Url(new TextEncoder().encode(JSON.stringify(options))),
      )
    );
  }

  it("withholds a broken invitation and preserves the configured RP and challenge after correction", async () => {
    expect(() =>
      inviteMessage("Fable", hostLink("conversations.arrakis.dev")),
    ).toThrow(/conversations.arrakis.dev.*conversations.kubemaster.com/);
    const message = inviteMessage("Fable", hostLink(new URL(origin).hostname));
    const link = new URL(message.split("\n").at(-1)!);
    const ceremony = await parseHostLink(link.hash);
    const request = creationOptions(ceremony!.options).publicKey!;
    expect(request.rp.id).toBe(link.hostname);
    expect(new Uint8Array(request.challenge as ArrayBuffer)).toEqual(
      new Uint8Array([4, 5, 6]),
    );
  });

  it("shows claimed invitation details and keeps the completed offer waiting for the inviter", async () => {
    const message = inviteMessage(
      "Fable & friends",
      hostLink(new URL(origin).hostname),
      "alice@example.com",
    );
    window.location.hash = new URL(message.split("\n").at(-1)!).hash;
    await pairHost(DESC, "Previously paired host");
    control.finishEnrollment.mockResolvedValue("registered-test-key");
    const user = userEvent.setup();
    renderWithProviders(<HostLink />);
    expect(await screen.findByText(/the link names/i)).toHaveTextContent(
      "alice@example.com",
    );
    expect(screen.getByText(/the link names/i)).toHaveTextContent(
      "Fable & friends",
    );
    expect(screen.queryByText(/your laptop started/i)).toBeNull();
    await user.click(
      screen.getByRole("checkbox", { name: /expected this invitation/i }),
    );
    await user.click(screen.getByRole("button", { name: "Create passkey" }));
    expect(await screen.findByTestId("host-link-done")).toHaveTextContent(
      /not trusted yet.*inviter/i,
    );
  });

  it("saves colleague invitations in sharedHosts without hijacking activeHost and shows only the pair code when vouched", async () => {
    const { makeTestHost } = await import("@/lib/testHost");
    const { sharedHost, removeSharedHost } = await import("@/lib/sharedHosts");
    const own = await makeTestHost();
    await pairHost(own.descriptor, "Robert's Mac");
    const message = inviteMessage(
      "Live debugging",
      hostLink(new URL(origin).hostname),
      "sjuul@arrakis.tech",
    );
    window.location.hash = new URL(message.split("\n").at(-1)!).hash;
    const vouch = {
      statement: { p: "cGF5bG9hZA", s: "c2ln" },
      host_key: own.key,
    };
    control.passkeyVouch.mockResolvedValue(vouch);
    control.finishEnrollment.mockImplementation(
      async (
        _host: unknown,
        _c: unknown,
        _o: unknown,
        vouchFor?: unknown,
      ) => {
        await (vouchFor as (id: string) => Promise<unknown>)("cred-id-invite");
        return "cred-id-invite";
      },
    );
    control.unlockHost.mockRejectedValue(
      new Error("no locally approved passkey for this relying party"),
    );

    const user = userEvent.setup();
    renderWithProviders(<HostLink />);
    await user.click(
      await screen.findByRole("checkbox", { name: /expected this invitation/i }),
    );
    await user.click(screen.getByRole("button", { name: "Create passkey" }));

    expect(await screen.findByTestId("pair-code")).toBeVisible();
    // No confusing second 12-char verification code alongside the pair code.
    expect(screen.queryByLabelText("Device verification code")).toBeNull();
    // Active personal host stays untouched; inviter's host lives in sharedHosts.
    expect(activeHost()?.id).toBe(own.id);
    expect(sharedHost(HOST)?.label).toBe("sjuul@arrakis.tech's host");

    await user.click(
      screen.getByRole("button", { name: "Open shared sessions" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      /has not approved your key yet/i,
    );

    removeSharedHost(HOST);
    unpairHost(own.id);
  });
});
