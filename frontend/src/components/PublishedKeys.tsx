import * as React from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ApiError, api, type PublishedBrowserKey } from "@/lib/api";
import { useAuth } from "@/lib/useAuth";
import { Button } from "@/components/ui/button";

/** What a published key is, in words a person can check against. */
export function keyStatus(key: PublishedBrowserKey): string {
  if (key.alg === "es256") return "Browser key";
  return key.linked
    ? "Current key of its machine"
    : "Not linked to a machine. It may be an old key";
}

/** The signed-in person's own published keys, with a way to remove them. */
export function PublishedKeys() {
  const { user } = useAuth();
  const [message, setMessage] = React.useState("");
  const email = user?.email ?? "";
  const cache = useQueryClient();
  const keys = useQuery({
    queryKey: ["own-published-keys", email],
    queryFn: async () =>
      (await api.userKeyDirectory(email, 50)).find(
        (person) => person.email.toLowerCase() === email.toLowerCase(),
      )?.keys ?? [],
    enabled: !!email,
  });
  const remove = useMutation({
    mutationFn: (kid: string) => api.removePublishedKey(kid),
    onSuccess: () => {
      setMessage("Key removed. Hosts that already trust it are not changed.");
      void keys.refetch();
      void cache.invalidateQueries({ queryKey: ["user-key-directory"] });
    },
    onError: (error) => {
      if (error instanceof ApiError && error.status === 404) {
        setMessage("That key was already removed.");
        void keys.refetch();
      } else if (error instanceof ApiError && error.status === 401) {
        setMessage("Sign in again to remove keys.");
      } else if (error instanceof ApiError) {
        setMessage(`Could not remove the key: ${error.message}`);
      } else {
        setMessage(
          "Could not confirm the key was removed. Check your connection and try again.",
        );
      }
    },
  });
  const confirmRemove = (key: PublishedBrowserKey) => {
    setMessage("");
    const comeBack =
      key.alg === "ed25519"
        ? "If this is the current key of a running machine, it is listed again the next time that machine connects (with CLI 0.95.0 or older, when its host restarts)."
        : "Publish this browser's key again from Advanced to list it again.";
    if (
      window.confirm(
        `Remove "${key.label}" (fingerprint ${key.kid.slice(0, 8)}…, published ${key.created_at.slice(0, 10)}) from your published keys?\n\nPeople can no longer find it to share with you. Hosts that already trust it are not changed. ${comeBack}`,
      )
    )
      remove.mutate(key.kid);
  };
  if (!email) return null;
  return (
    <section className="space-y-3" aria-labelledby="published-keys-heading">
      <div>
        <h2 id="published-keys-heading" className="text-base font-semibold">
          Your published keys
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          Keys people can find when they share with you. Each machine lists one
          coding agent key. To check which key a machine uses, run{" "}
          <code>conversations credential agent-key</code> on it and compare the
          key id.
        </p>
      </div>
      {keys.error && <p role="alert">{keys.error.message}</p>}
      {keys.isLoading && <p className="text-sm">Loading your keys…</p>}
      {keys.data?.length === 0 && (
        <p className="text-sm">You have not published any keys.</p>
      )}
      <ul className="space-y-3">
        {keys.data?.map((key) => (
          <li key={key.kid} className="space-y-1 rounded-md border p-3">
            <p className="text-sm font-medium">{key.label}</p>
            <p className="text-xs text-muted-foreground">
              {keyStatus(key)} · published {key.created_at.slice(0, 10)}
            </p>
            <code className="block break-all select-all text-xs">
              {key.kid}
            </code>
            <Button
              size="sm"
              variant="outline"
              disabled={remove.isPending}
              aria-label={`Remove ${key.label} (${key.kid})`}
              onClick={() => confirmRemove(key)}
            >
              Remove
            </Button>
          </li>
        ))}
      </ul>
      {message && (
        <p role="status" className="text-sm">
          {message}
        </p>
      )}
    </section>
  );
}
