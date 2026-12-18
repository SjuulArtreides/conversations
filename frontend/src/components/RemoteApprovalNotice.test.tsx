import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { RemoteApprovalNotice } from "./RemoteApprovalNotice";
import { hostControl, HostControlError, unlockAgain } from "@/lib/hostControl";

vi.mock("@/lib/hostControl", async (original) => ({
  ...(await original<typeof import("@/lib/hostControl")>()),
  unlockAgain: vi.fn().mockResolvedValue(undefined),
}));

const ID = "A".repeat(43);

function renderNotice(onRetry = vi.fn()) {
  render(
    <RemoteApprovalNotice
      hostId="host-1"
      off={{ label: "Robert's laptop", credId: ID }}
      onRetry={onRetry}
    />,
  );
  return onRetry;
}

describe("RemoteApprovalNotice", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.mocked(unlockAgain).mockResolvedValue(undefined);
  });

  it("shows the passkey, the exact command and copies it", async () => {
    const user = userEvent.setup();
    renderNotice();
    expect(
      screen.getByText("Your passkey 'Robert's laptop' can't approve browsers remotely yet."),
    ).toBeInTheDocument();
    expect(
      screen.getByText(`conversations passkey allow-remote-approval ${ID}`),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Copy command" }));
    expect(await navigator.clipboard.readText()).toBe(
      `conversations passkey allow-remote-approval ${ID}`,
    );
  });

  it("names the newest passkey and says one is enough when several cannot approve", () => {
    render(
      <RemoteApprovalNotice
        hostId="host-1"
        off={{ label: "New laptop", credId: ID, count: 2 }}
        onRetry={vi.fn()}
      />,
    );
    expect(
      screen.getByText("Your passkey 'New laptop' can't approve browsers remotely yet."),
    ).toBeInTheDocument();
    expect(screen.getByText(/This host has 2 passkeys that can't approve yet/)).toBeInTheDocument();
    expect(
      screen.getByText(`conversations passkey allow-remote-approval ${ID}`),
    ).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "Copy command" })).toHaveLength(1);
  });

  it("explains a host with no approver passkey, without a command to copy", async () => {
    const user = userEvent.setup();
    const open = vi.spyOn(hostControl, "openHostAccess").mockResolvedValue("opened");
    render(
      <RemoteApprovalNotice
        hostId="host-1"
        off={{ label: "", credId: "", noPasskey: true }}
        onRetry={vi.fn()}
      />,
    );
    expect(
      screen.getByText("No passkey on this host can approve browsers from other machines yet."),
    ).toBeInTheDocument();
    expect(screen.getByText(/choose Add a\s+device to add a passkey/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Copy command" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Open Host access on my laptop" }));
    expect(open).toHaveBeenCalledWith("host-1", undefined);
  });

  it("guards a passkey id that starts with a dash", () => {
    render(
      <RemoteApprovalNotice
        hostId="host-1"
        off={{ label: "x", credId: `-${"A".repeat(42)}` }}
        onRetry={vi.fn()}
      />,
    );
    expect(
      screen.getByText(`conversations passkey allow-remote-approval -- -${"A".repeat(42)}`),
    ).toBeInTheDocument();
  });

  it("opens Host access on the laptop and says so", async () => {
    const user = userEvent.setup();
    const open = vi.spyOn(hostControl, "openHostAccess").mockResolvedValue("opened");
    renderNotice();
    await user.click(screen.getByRole("button", { name: "Open Host access on my laptop" }));
    expect(open).toHaveBeenCalledWith("host-1", ID);
    expect(
      await screen.findByText("Check the laptop running this host: a Host access tab just opened."),
    ).toBeInTheDocument();
  });

  it("says when it was opened a moment ago and when it failed", async () => {
    const user = userEvent.setup();
    const open = vi
      .spyOn(hostControl, "openHostAccess")
      .mockResolvedValueOnce("rate_limited")
      .mockRejectedValueOnce(new HostControlError("The host is offline.", "offline"));
    renderNotice();
    const button = screen.getByRole("button", { name: "Open Host access on my laptop" });
    await user.click(button);
    expect(await screen.findByText(/opened a moment ago/)).toBeInTheDocument();
    await user.click(button);
    expect(await screen.findByText("The host is offline.")).toBeInTheDocument();
    expect(open).toHaveBeenCalledTimes(2);
  });

  it("renews the browser's access and channel before retrying", async () => {
    const user = userEvent.setup();
    const retry = renderNotice();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(retry).toHaveBeenCalledTimes(1));
    expect(unlockAgain).toHaveBeenCalledWith("host-1");
  });

  it("does not retry when the new approval fails", async () => {
    const user = userEvent.setup();
    vi.mocked(unlockAgain).mockRejectedValue(new Error("Passkey cancelled."));
    const retry = renderNotice();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("Passkey cancelled.")).toBeInTheDocument();
    expect(retry).not.toHaveBeenCalled();
  });
});
