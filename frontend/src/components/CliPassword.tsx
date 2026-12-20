import * as React from "react";
import { useQueryClient } from "@tanstack/react-query";
import { ApiError, api } from "@/lib/api";
import { AUTH_QUERY_KEY, useAuth } from "@/lib/useAuth";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

/**
 * Set the password the CLI logs in with. Only shown where the server has both
 * Google sign-in and passwords, and only a Google session may set it.
 */
export function CliPassword() {
  const { user, googleEnabled, passwordEnabled } = useAuth();
  const queryClient = useQueryClient();
  const [password, setPassword] = React.useState("");
  const [confirmation, setConfirmation] = React.useState("");
  const [error, setError] = React.useState<string | null>(null);
  const [submitting, setSubmitting] = React.useState(false);
  const [saved, setSaved] = React.useState(false);

  if (!user || !googleEnabled || !passwordEnabled) return null;

  async function onSubmit(event: React.FormEvent) {
    event.preventDefault();
    setError(null);
    setSaved(false);
    if (password !== confirmation) {
      setError("Passwords do not match.");
      return;
    }

    setSubmitting(true);
    try {
      await api.setPassword(password);
      setPassword("");
      setConfirmation("");
      setSaved(true);
    } catch (err) {
      setError(
        err instanceof ApiError
          ? err.message
          : "Could not set the password. Please try again.",
      );
      // The session is no longer what this form assumed: read it again.
      if (err instanceof ApiError && (err.status === 401 || err.status === 403))
        void queryClient.invalidateQueries({ queryKey: AUTH_QUERY_KEY });
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <section className="space-y-3" aria-labelledby="cli-password-heading">
      <div>
        <h2 id="cli-password-heading" className="text-base font-semibold">
          CLI password
        </h2>
        <p className="mt-1 text-sm text-muted-foreground">
          <code>conversations login</code> signs in with {user.email} and this
          password. Setting it signs out your other browser sessions and CLI
          logins.
        </p>
      </div>
      {user.can_set_password ? (
        <form onSubmit={onSubmit} className="flex max-w-sm flex-col gap-3">
          <label className="flex flex-col gap-1 text-sm">
            <span className="font-medium">New password</span>
            <Input
              type="password"
              required
              minLength={8}
              autoComplete="new-password"
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              placeholder="At least 8 characters"
            />
          </label>
          <label className="flex flex-col gap-1 text-sm">
            <span className="font-medium">Confirm new password</span>
            <Input
              type="password"
              required
              minLength={8}
              autoComplete="new-password"
              value={confirmation}
              onChange={(event) => setConfirmation(event.target.value)}
            />
          </label>
          {error && (
            <p
              role="alert"
              className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive-foreground"
            >
              {error}
            </p>
          )}
          {saved && (
            <p role="status" className="text-sm">
              Password set. Run <code>conversations login</code> again on your
              machines.
            </p>
          )}
          <Button type="submit" disabled={submitting} className="self-start">
            {submitting ? "Please wait…" : "Set password"}
          </Button>
        </form>
      ) : (
        <p className="text-sm">
          To set or change the password, sign out and sign in again with Google.
        </p>
      )}
    </section>
  );
}
