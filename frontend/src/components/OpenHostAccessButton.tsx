import * as React from "react";
import { hostControl } from "@/lib/hostControl";
import { Button } from "./ui/button";

/**
 * Asks the host to open its Host access page in a browser on its own machine,
 * with `credId` (any credential, if given) brought into view. Changes nothing
 * on the host; the one-time link only ever reaches that machine's browser.
 */
export function OpenHostAccessButton({
  hostId,
  credId,
}: {
  hostId: string;
  credId?: string;
}) {
  const [opening, setOpening] = React.useState(false);
  const [message, setMessage] = React.useState<string | null>(null);
  const [failed, setFailed] = React.useState(false);

  const open = async () => {
    setOpening(true);
    setMessage(null);
    setFailed(false);
    try {
      const state = await hostControl.openHostAccess(hostId, credId);
      setMessage(
        state === "opened"
          ? "Check the laptop running this host: a Host access tab just opened."
          : "Host access was opened a moment ago. Check the laptop, or wait 30 seconds to ask again.",
      );
    } catch (err) {
      setFailed(true);
      setMessage(err instanceof Error ? err.message : String(err));
    } finally {
      setOpening(false);
    }
  };

  return (
    <>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={opening}
        onClick={() => void open()}
      >
        {opening ? "Opening…" : "Open Host access on my laptop"}
      </Button>
      {message && (
        <p
          role={failed ? undefined : "status"}
          className={failed ? "text-destructive" : "text-muted-foreground"}
        >
          {message}
        </p>
      )}
    </>
  );
}
