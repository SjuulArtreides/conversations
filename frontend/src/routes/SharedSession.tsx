import * as React from "react";
import {
  Link,
  Navigate,
  useLocation,
  useNavigate,
  useParams,
  useSearchParams,
} from "react-router-dom";
import { useQuery } from "@tanstack/react-query";
import { api } from "@/lib/api";
import { hostControl, HostControlError } from "@/lib/hostControl";
import { isPinned, pairedHost } from "@/lib/hostPairing";
import {
  saveSharedHost,
  sharedHost,
  type SharedHost,
} from "@/lib/sharedHosts";
import { parseDescriptor, type PinnedHost } from "@/lib/hostStatements";
import { listSessions } from "@/lib/privateChannel";
import { loadBrowserKey, toBase64 } from "@/lib/hostAuth";
import { shareCode } from "@/lib/pairCode";
import { useBrowserPublication } from "@/lib/browserPublication";
import { useLocalHost } from "@/lib/localHost";
import { BrowserKeyPrompt } from "@/components/BrowserKeyPrompt";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/states";

const POLL_MS = 4000;

export interface ParsedSharedLink {
  host: PinnedHost;
  descriptor: string;
  from: string | null;
  title: string | null;
}

/**
 * Parse `#host=<descriptor>&from=<email>&title=<title>` from a private share
 * link. The fragment stays in the browser and is never sent to the server.
 */
export async function parseSharedLink(
  hash: string,
): Promise<ParsedSharedLink | null> {
  const params = new URLSearchParams(hash.replace(/^#/, ""));
  const descriptor = params.get("host") ?? "";
  if (!descriptor) return null;
  try {
    const host = await parseDescriptor(descriptor);
    return {
      host,
      descriptor,
      from: params.get("from")?.trim() || null,
      title: params.get("title")?.trim() || null,
    };
  } catch {
    return null;
  }
}

export function buildSharedLink(
  origin: string,
  sessionId: string,
  descriptor: string,
  options: { from?: string | null; title?: string | null } = {},
): string {
  const url = new URL(`/shared/${encodeURIComponent(sessionId)}`, origin);
  const fragment = new URLSearchParams();
  fragment.set("host", descriptor);
  if (options.from?.trim()) fragment.set("from", options.from.trim());
  if (options.title?.trim()) fragment.set("title", options.title.trim());
  url.hash = fragment.toString();
  return url.href;
}

export function SharedSession() {
  const { id = "" } = useParams<{ id: string }>();
  const location = useLocation();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const local = useLocalHost();
  const [linkTitle, setLinkTitle] = React.useState<string | null>(null);
  const [invalidLink, setInvalidLink] = React.useState(false);
  const [resolvedHost, setResolvedHost] = React.useState<{
    id: string;
    key: string;
    label: string;
    ownerEmail?: string;
  } | null>(null);
  const [parsing, setParsing] = React.useState(true);

  const paramHostId = searchParams.get("host");

  React.useEffect(() => {
    let cancelled = false;
    setInvalidLink(false);
    setParsing(true);
    void (async () => {
      if (location.hash) {
        const parsed = await parseSharedLink(location.hash);
        if (cancelled) return;
        if (!parsed) {
          setInvalidLink(true);
          setParsing(false);
          return;
        }
        setLinkTitle(parsed.title);
        const ownPaired = pairedHost(parsed.host.id);
        if (ownPaired && isPinned(ownPaired)) {
          setResolvedHost({
            id: ownPaired.id,
            key: ownPaired.key,
            label: ownPaired.label,
          });
        } else {
          const saved: SharedHost = await saveSharedHost(parsed.descriptor, {
            ownerEmail: parsed.from,
            authMode: "browser-key",
          });
          if (cancelled) return;
          setResolvedHost({
            id: saved.id,
            key: saved.key,
            label: saved.label,
            ownerEmail: saved.ownerEmail,
          });
        }
        setParsing(false);
        navigate(
          `/shared/${encodeURIComponent(id)}?host=${encodeURIComponent(parsed.host.id)}`,
          { replace: true },
        );
        return;
      }
      if (paramHostId) {
        const ownPaired = pairedHost(paramHostId);
        if (ownPaired && isPinned(ownPaired)) {
          setResolvedHost({
            id: ownPaired.id,
            key: ownPaired.key,
            label: ownPaired.label,
          });
        } else {
          const shared = sharedHost(paramHostId);
          if (shared) {
            setResolvedHost({
              id: shared.id,
              key: shared.key,
              label: shared.label,
              ownerEmail: shared.ownerEmail,
            });
          } else {
            setResolvedHost(null);
          }
        }
      } else {
        setResolvedHost(null);
      }
      setParsing(false);
    })();
    return () => {
      cancelled = true;
    };
  }, [id, location.hash, paramHostId, navigate]);

  const { registration } = useBrowserPublication(!local.local && !!resolvedHost);
  const browserKeyQuery = useQuery({
    queryKey: ["browser-public-key"],
    queryFn: loadBrowserKey,
    enabled: !!resolvedHost,
  });
  const safetyCodeQuery = useQuery({
    queryKey: [
      "shared-session-code",
      resolvedHost?.key,
      browserKeyQuery.data?.kid,
    ],
    queryFn: () =>
      shareCode(resolvedHost!.key, toBase64(browserKeyQuery.data!.publicRaw)),
    enabled: !!resolvedHost?.key && !!browserKeyQuery.data,
    staleTime: Infinity,
  });

  const probe = useQuery({
    queryKey: ["shared-session-probe", resolvedHost?.id, id],
    queryFn: () =>
      hostControl.privateRead(
        resolvedHost!.id,
        (channel) => listSessions(channel),
        { allowUnlock: false },
      ),
    enabled: !parsing && !!resolvedHost && !!id,
    retry: false,
    refetchInterval: POLL_MS,
  });

  const hasSession = probe.data?.some((session) => session.id === id) ?? false;
  const offline =
    probe.error instanceof HostControlError && probe.error.code === "offline";
  const missingHost = !parsing && !invalidLink && !resolvedHost;

  const fallbackCopy = useQuery({
    queryKey: ["session", id],
    queryFn: () => api.getSession(id),
    enabled: !local.local && !!id && (missingHost || offline),
    retry: false,
  });

  if (local.local) {
    return <Navigate replace to={`/private/${encodeURIComponent(id)}`} />;
  }

  if (parsing) {
    return <Spinner label="Opening shared session…" />;
  }

  if (invalidLink) {
    return (
      <div
        className="mx-auto max-w-xl space-y-3 p-4"
        data-testid="shared-link-invalid"
      >
        <h1 className="text-xl font-semibold">Share link is not valid</h1>
        <p className="text-sm text-muted-foreground">
          Ask the sender to copy a fresh share link from their session.
        </p>
        <Link
          to="/?scope=shared"
          className="inline-block rounded-md border border-border px-3 py-1.5 text-sm hover:bg-accent"
        >
          Back to shared sessions
        </Link>
      </div>
    );
  }

  if (missingHost) {
    if (fallbackCopy.isLoading) {
      return <Spinner label="Checking for a shared copy…" />;
    }
    if (fallbackCopy.isSuccess && fallbackCopy.data) {
      return <Navigate replace to={`/sessions/${encodeURIComponent(id)}`} />;
    }
    return (
      <div
        className="mx-auto max-w-xl space-y-3 p-4"
        data-testid="shared-host-missing"
      >
        <h1 className="text-xl font-semibold">Host details missing</h1>
        <p className="text-sm text-muted-foreground">
          Ask the sender to send the full share link so this browser can connect
          to their host directly.
        </p>
        <Link
          to="/?scope=shared"
          className="inline-block rounded-md border border-border px-3 py-1.5 text-sm hover:bg-accent"
        >
          Back to shared sessions
        </Link>
      </div>
    );
  }

  if (hasSession && resolvedHost) {
    return (
      <Navigate
        replace
        to={`/private/${encodeURIComponent(id)}?host=${encodeURIComponent(resolvedHost.id)}`}
      />
    );
  }

  const owner = resolvedHost?.ownerEmail || resolvedHost?.label || "the owner";
  const waitingForApproval =
    probe.error instanceof HostControlError &&
    (probe.error.code === "refused" ||
      probe.error.code === "untrusted" ||
      probe.error.code === "locked");
  const connectedWithoutGrant = probe.isSuccess && !hasSession;

  return (
    <div className="mx-auto max-w-xl space-y-4 p-4" data-testid="shared-session">
      <div className="space-y-1">
        <h1 className="text-xl font-semibold">
          {linkTitle ? `Shared session: ${linkTitle}` : "Shared session"}
        </h1>
        <p className="text-sm text-muted-foreground">
          From {owner}. Connecting directly to their host without changing your
          own hosts list.
        </p>
      </div>

      {registration.data === false && (
        <BrowserKeyPrompt
          inline
          reason={`Publish this browser’s public key so ${owner} can find and approve you in their Share dialog.`}
        />
      )}

      {probe.isLoading && !probe.error && (
        <Spinner label={`Connecting to ${owner}…`} />
      )}

      {offline && (
        <div
          className="space-y-3 rounded-lg border border-border p-4 text-sm"
          role="status"
        >
          <p className="font-medium">{owner}’s host is offline right now.</p>
          <p className="text-muted-foreground">
            This page will connect automatically once their host is back online.
          </p>
          {fallbackCopy.isSuccess && fallbackCopy.data && (
            <Link
              to={`/sessions/${encodeURIComponent(id)}`}
              className="inline-block rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground hover:bg-primary/90"
            >
              Read offline copy
            </Link>
          )}
        </div>
      )}

      {connectedWithoutGrant && (
        <div
          className="space-y-2 rounded-lg border border-border p-4 text-sm"
          role="status"
        >
          <p className="font-medium">Waiting for access to this session</p>
          <p className="text-muted-foreground">
            {owner}’s host trusts this browser, but hasn’t granted access to
            this session yet (or access was removed). Checking automatically…
          </p>
        </div>
      )}

      {waitingForApproval && (
        <div
          className="space-y-3 rounded-lg border border-border p-4 text-sm"
          data-testid="shared-waiting-approval"
        >
          <p className="font-medium">
            Waiting for {owner} to approve this browser
          </p>
          <p className="text-muted-foreground">
            Compare this 6-word safety code with {owner} once. You won’t need to
            do this again for future sessions they share with you.
          </p>
          {safetyCodeQuery.data && (
            <code
              data-testid="share-code"
              className="block rounded-md bg-muted px-3 py-2 text-base font-semibold tracking-wide"
            >
              {safetyCodeQuery.data}
            </code>
          )}
          <p className="text-xs text-muted-foreground">
            Checking automatically — this page opens the session as soon as{" "}
            {owner} approves.
          </p>
        </div>
      )}

      {probe.error && !offline && !waitingForApproval && (
        <div
          className="space-y-2 rounded-lg border border-destructive/40 p-4 text-sm"
          role="alert"
        >
          <p className="font-medium">Could not reach {owner}’s host</p>
          <p className="text-muted-foreground">
            {(probe.error as Error).message}
          </p>
          <Button
            size="sm"
            variant="outline"
            onClick={() => void probe.refetch()}
          >
            Try again
          </Button>
        </div>
      )}
    </div>
  );
}
