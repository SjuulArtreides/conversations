import { OpenHostAccessButton } from "./OpenHostAccessButton";
import { Button } from "./ui/button";

/**
 * The key being shared with is already trusted on the host under a name that
 * does not include this person's email. Never offers to grant it: the person
 * on the host checks the safety code, removes the old entry and shares again.
 */
export function AliasMismatchNotice({
  hostId,
  email,
  label,
  kid,
  onRetry,
}: {
  hostId: string;
  email: string;
  label: string;
  kid: string;
  onRetry: () => void;
}) {
  return (
    <div
      role="alert"
      className="space-y-2 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2.5 text-xs"
    >
      <p className="font-medium text-destructive">
        {email}'s browser is already trusted on your host as '{label}'. That
        name doesn't include their email, so the host can't tell it's the same
        person.
      </p>
      <p className="text-muted-foreground">
        Check the 6 words with them. If they match, remove '{label}' in Host
        access on the laptop running this host, then share again.
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <OpenHostAccessButton hostId={hostId} credId={kid} />
        <Button type="button" size="sm" onClick={onRetry}>
          Try again
        </Button>
      </div>
    </div>
  );
}
