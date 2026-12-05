import { useQuery } from "@tanstack/react-query";
import { Button } from "@/components/ui/button";
import { useBrowserPublication } from "@/lib/browserPublication";
import { connectApprovedHost } from "@/lib/hostDiscovery";

/** How often a published browser asks its account's machines for approval. */
export const APPROVAL_POLL_MS = 5000;

export function usePublishedBrowserDiscovery(enabled: boolean) {
  const { key, registration, publish } = useBrowserPublication(enabled);
  const published = publish.isSuccess || registration.data === true;
  const connected = useQuery({
    queryKey: ["approved-host", key.data?.kid],
    enabled: enabled && published && !!key.data,
    queryFn: connectApprovedHost,
    refetchInterval: APPROVAL_POLL_MS,
    retry: false,
  });

  return { browserKey: key, published, publish, connected };
}

export function PublishBrowserFingerprint({
  browserKey: key,
  published,
  publish,
  connected,
}: ReturnType<typeof usePublishedBrowserDiscovery>) {
  return (
    <div className="mt-3 space-y-2">
      {published && key.data ? (
        <>
          <p role="status">
            {connected.data
              ? "This browser was approved. Loading your sessions…"
              : "Fingerprint published. Waiting for approval on your machine…"}
          </p>
          <code className="block break-all select-all text-xs">
            {key.data.kid}
          </code>
          <p className="text-muted-foreground">
            On your machine, open local Conversations and go to Settings →
            Host access. Under Waiting for approval, check that the
            fingerprint there matches the one above and choose Approve. This
            browser connects on its own once the machine approves it.
          </p>
        </>
      ) : (
        <Button
          disabled={!key.data || publish.isPending}
          onClick={() => publish.mutate("My browser")}
        >
          {publish.isPending ? "Publishing…" : "Publish my fingerprint"}
        </Button>
      )}
      {(key.error || publish.error) && (
        <p role="alert" className="text-destructive">
          {key.error?.message ?? publish.error?.message}
        </p>
      )}
    </div>
  );
}
