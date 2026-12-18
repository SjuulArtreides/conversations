import { Button } from "./ui/button";

/** The key being shared with is already trusted on the host under a matching label. */
export function AlreadyTrustedNotice({
  email,
  label,
  noun,
  busy = false,
  limit,
  onGive,
}: {
  email: string;
  label: string;
  noun?: "project" | "session";
  busy?: boolean;
  /** Plain words for why access cannot be added from here, when it cannot. */
  limit?: string;
  /** Absent when the existing key cannot be given access from here. */
  onGive?: () => void;
}) {
  return (
    <div
      role="status"
      className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-card/60 px-3 py-2 text-xs"
    >
      <span>
        {email}'s browser is already trusted on your host as '{label}'.
        {limit && <> {limit}</>}
      </span>
      {onGive && (
        <Button type="button" size="sm" disabled={busy} onClick={onGive}>
          {busy ? "Sharing…" : `Give ${noun ?? "session"} access`}
        </Button>
      )}
    </div>
  );
}
