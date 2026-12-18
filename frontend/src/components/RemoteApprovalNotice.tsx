import * as React from "react";
import {
  hostControl,
  unlockAgain,
  type RemoteApprovalOff,
} from "@/lib/hostControl";
import { allowRemoteApprovalCommand } from "@/lib/shareHelpers";
import { Button } from "./ui/button";

/**
 * Shown when the host refused to approve someone's browser because the passkey
 * it would ask for cannot approve browsers remotely. Turning that on stays a
 * local action on the host's own machine; this only explains and points there.
 */
export function RemoteApprovalNotice({
  hostId,
  off,
  onRetry,
}: {
  hostId: string;
  off: RemoteApprovalOff;
  onRetry: () => void;
}) {
  const [copiedId, setCopiedId] = React.useState<string | null>(null);
  const [opening, setOpening] = React.useState(false);
  const [openMessage, setOpenMessage] = React.useState<string | null>(null);
  const [openFailed, setOpenFailed] = React.useState(false);

  const copy = async (credId: string) => {
    try {
      await navigator.clipboard.writeText(allowRemoteApprovalCommand(credId));
      setCopiedId(credId);
    } catch {
      setCopiedId(null);
    }
  };
  const openHostAccess = async () => {
    setOpening(true);
    setOpenMessage(null);
    setOpenFailed(false);
    try {
      const state = await hostControl.openHostAccess(hostId, off.noPasskey ? undefined : off.credId);
      setOpenMessage(
        state === "opened"
          ? "Check the laptop running this host: a Host access tab just opened."
          : "Host access was opened a moment ago. Check the laptop, or wait 30 seconds to ask again.",
      );
    } catch (err) {
      setOpenFailed(true);
      setOpenMessage(err instanceof Error ? err.message : String(err));
    } finally {
      setOpening(false);
    }
  };
  const [retryError, setRetryError] = React.useState<string | null>(null);
  const retry = async () => {
    setRetryError(null);
    try {
      // The passkey's new permissions only reach a fresh unlock, and the open
      // channel is still bound to the old delegation, so close it too.
      await unlockAgain(hostId);
    } catch (err) {
      setRetryError(err instanceof Error ? err.message : String(err));
      return;
    }
    onRetry();
  };

  return (
    <div
      role="alert"
      className="space-y-2 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2.5 text-xs"
    >
      {off.noPasskey ? (
        <>
          <p className="font-medium text-destructive">
            No passkey on this host can approve browsers from other machines yet.
          </p>
          <p className="text-muted-foreground">
            On the laptop running this host, open Host access and choose Add a
            device to add a passkey. New passkeys can approve remotely by
            default.
          </p>
        </>
      ) : (
        <>
          <p className="font-medium text-destructive">
            Your passkey '{off.label}' can't approve browsers remotely yet.
          </p>
          <p className="text-muted-foreground">
            On the laptop running this host, run this command, then try again:
          </p>
          <code className="block break-all rounded bg-muted px-2 py-1.5 select-all">
            {allowRemoteApprovalCommand(off.credId)}
          </code>
          {off.count && (
            <p className="text-muted-foreground">
              This host has {off.count} passkeys that can't approve yet.
              Turning it on for this one is enough.
            </p>
          )}
          <div>
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => void copy(off.credId)}
            >
              {copiedId === off.credId ? "Command copied" : "Copy command"}
            </Button>
          </div>
        </>
      )}
      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={opening}
          onClick={() => void openHostAccess()}
        >
          {opening ? "Opening…" : "Open Host access on my laptop"}
        </Button>
        <Button type="button" size="sm" onClick={() => void retry()}>
          Try again
        </Button>
      </div>
      {retryError && <p className="text-destructive">{retryError}</p>}
      {openMessage && (
        <p
          role={openFailed ? undefined : "status"}
          className={openFailed ? "text-destructive" : "text-muted-foreground"}
        >
          {openMessage}
        </p>
      )}
    </div>
  );
}
