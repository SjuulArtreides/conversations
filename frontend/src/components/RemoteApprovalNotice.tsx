import * as React from "react";
import { unlockAgain, type RemoteApprovalOff } from "@/lib/hostControl";
import { allowRemoteApprovalCommand } from "@/lib/shareHelpers";
import { OpenHostAccessButton } from "./OpenHostAccessButton";
import { Button } from "./ui/button";

/**
 * Shown when the host refused to approve someone's browser because no passkey
 * it could ask can approve browsers remotely. Turning that on stays a local
 * action on the host's own machine; this only explains and points there.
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
  const [copied, setCopied] = React.useState(false);
  const [retryError, setRetryError] = React.useState<string | null>(null);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(allowRemoteApprovalCommand(off.credId));
      setCopied(true);
    } catch {
      setCopied(false);
    }
  };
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
          <div className="flex flex-wrap items-center gap-2">
            <OpenHostAccessButton hostId={hostId} />
            <Button type="button" size="sm" onClick={() => void retry()}>
              Try again
            </Button>
          </div>
        </>
      ) : (
        <>
          <p className="font-medium text-destructive">
            Your passkey '{off.label}' can't approve browsers remotely yet.
          </p>
          <p className="text-muted-foreground">
            Turn on remote approvals for it on the laptop running this host,
            then try again. Either:
          </p>
          <div className="space-y-1.5">
            <p className="text-muted-foreground">
              Open Host access there and choose Turn on remote approvals for '
              {off.label}'
            </p>
            <OpenHostAccessButton hostId={hostId} credId={off.credId} />
          </div>
          <div className="space-y-1.5">
            <p className="text-muted-foreground">
              Or run this command on that laptop:
            </p>
            <code className="block break-all rounded bg-muted px-2 py-1.5 select-all">
              {allowRemoteApprovalCommand(off.credId)}
            </code>
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => void copy()}
            >
              {copied ? "Command copied" : "Copy command"}
            </Button>
          </div>
          {off.count && (
            <p className="text-muted-foreground">
              This host has {off.count} passkeys that can't approve yet.
              Turning it on for this one is enough.
            </p>
          )}
          <Button type="button" size="sm" onClick={() => void retry()}>
            Try again
          </Button>
        </>
      )}
      {retryError && <p className="text-destructive">{retryError}</p>}
    </div>
  );
}
