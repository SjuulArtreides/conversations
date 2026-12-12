import * as React from "react";
import { useLocation } from "react-router-dom";
import { useAuth } from "@/lib/useAuth";
import { useLocalHost } from "@/lib/localHost";
import { usePairedHosts } from "@/lib/hostPairing";
import { useBrowserPublication } from "@/lib/browserPublication";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { useToast } from "./ui/toast";

const DISMISSED_KEY = "conversations.browser-key-prompt-dismissed";

export function defaultBrowserLabel(
  userAgent: string = typeof navigator !== "undefined"
    ? navigator.userAgent
    : "",
): string {
  const browser = /Edg\//.test(userAgent)
    ? "Edge"
    : /Firefox\//.test(userAgent)
      ? "Firefox"
      : /Chrome\/|CriOS\//.test(userAgent)
        ? "Chrome"
        : /Safari\//.test(userAgent)
          ? "Safari"
          : "Browser";
  const os = /iPhone|iPad|iPod/.test(userAgent)
    ? "iOS"
    : /Android/.test(userAgent)
      ? "Android"
      : /Macintosh|Mac OS X/.test(userAgent)
        ? "macOS"
        : /Windows/.test(userAgent)
          ? "Windows"
          : /Linux/.test(userAgent)
            ? "Linux"
            : "";
  if (browser === "Browser" && !os) return "This browser";
  return os ? `${browser} on ${os}` : browser;
}

const SUPPRESSED_PREFIXES = [
  "/login",
  "/reset-password",
  "/verify-email",
  "/host-link",
  "/settings",
  "/shared/",
  "/private/",
  "/sessions/",
  "/live/",
];

export function BrowserKeyPrompt({
  inline = false,
  reason,
}: {
  inline?: boolean;
  reason?: string;
}) {
  const { user } = useAuth();
  const local = useLocalHost();
  const { hosts: pairedHosts } = usePairedHosts();
  const { pathname } = useLocation();
  const { toast } = useToast();
  // On `/` with no paired hosts, SessionList already renders the inline
  // "Set up this browser" card with PublishBrowserFingerprint.
  const suppressed =
    !inline &&
    (SUPPRESSED_PREFIXES.some(
      (prefix) => pathname === prefix || pathname.startsWith(prefix),
    ) ||
      (pathname === "/" && pairedHosts.length === 0));
  const enabled = !local.local && !!user && !suppressed;
  const { key, registration, publish } = useBrowserPublication(enabled);
  const [label, setLabel] = React.useState(() => defaultBrowserLabel());
  const [dismissedKey, setDismissedKey] = React.useState<string | null>(() => {
    try {
      return localStorage.getItem(DISMISSED_KEY);
    } catch {
      return null;
    }
  });

  if (!enabled) return null;
  if (!key.data) return null;
  if (registration.data !== false || publish.isSuccess) return null;
  const accountScopedKey = `${user!.email}:${key.data.kid}`;
  if (!inline && dismissedKey === accountScopedKey) return null;

  const dismiss = () => {
    try {
      localStorage.setItem(DISMISSED_KEY, accountScopedKey);
    } catch {
      // Ignore storage quota errors.
    }
    setDismissedKey(accountScopedKey);
  };

  const submit = (event: React.FormEvent) => {
    event.preventDefault();
    const trimmed = label.trim() || defaultBrowserLabel();
    publish.mutate(trimmed, {
      onSuccess: () => {
        toast("Browser public key published.");
      },
    });
  };

  return (
    <div
      data-testid={inline ? "browser-key-prompt-inline" : "browser-key-prompt"}
      className={
        inline
          ? "space-y-3 rounded-lg border border-primary/40 bg-primary/5 p-4 text-sm"
          : "border-b border-primary/25 bg-primary/5"
      }
    >
      <form
        onSubmit={submit}
        className={
          inline
            ? "space-y-3"
            : "mx-auto flex max-w-5xl flex-wrap items-center gap-3 px-4 py-2.5 text-sm"
        }
      >
        <div className="min-w-0 flex-1 space-y-0.5">
          <p className="font-medium text-foreground">
            {inline
              ? "Publish this browser’s public key"
              : "Let teammates share sessions with this browser"}
          </p>
          <p className="text-xs text-muted-foreground">
            {reason ??
              "Publishes only this browser’s public key so teammates can find you. It grants no access until a host owner explicitly approves it."}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Input
            aria-label="Browser name"
            value={label}
            maxLength={80}
            onChange={(e) => setLabel(e.target.value)}
            className="h-8 w-44 text-xs"
          />
          <Button type="submit" size="sm" disabled={publish.isPending}>
            {publish.isPending ? "Publishing…" : "Publish browser key"}
          </Button>
          {!inline && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={publish.isPending}
              onClick={dismiss}
            >
              Not now
            </Button>
          )}
        </div>
        {publish.error && (
          <p role="alert" className="w-full text-xs text-destructive">
            {publish.error.message}
          </p>
        )}
      </form>
    </div>
  );
}
