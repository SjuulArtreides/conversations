/**
 * Fires when the page likely just resumed after a background/suspend: the tab
 * became visible again, the browser restored it from the back-forward cache, or
 * the network came back up. Mobile Safari (and Chrome under aggressive battery
 * saving) silently drops long-lived fetches and WebRTC data channels while a
 * tab is suspended; when the tab comes back the transports are dead but no
 * `close`/`error`/`onclose` fires. The only reliable signal the tab has
 * resumed is one of these DOM events. Listeners use them to tear down and
 * re-establish their own connections.
 *
 * Listeners run under try/catch: one bad listener never swallows a resume for
 * the others. Every listener in the set is called once per fired event.
 *
 * Each listener receives a {@link ResumeContext}. Brief tab switches (a
 * second of inattention on the desktop) also produce a `visibilitychange`,
 * which must not disturb a working connection. The context exposes how long
 * the page was hidden so a listener can skip those; `pageshow` (persisted),
 * `online` and `resume` always indicate an actual transport-breaking event.
 */

export type ResumeKind = "visibilitychange" | "pageshow" | "online" | "resume";

export interface ResumeContext {
  kind: ResumeKind;
  /**
   * Milliseconds the page was hidden before this event, or `null` when it
   * did not pass through `visibilitychange: hidden` first (`online` from a
   * network change on a visible page, `resume` from the Page Lifecycle API,
   * `pageshow` on an initial load).
   */
  hiddenMs: number | null;
}

/**
 * Below this, a bare `visibilitychange: visible` is assumed to be an ordinary
 * tab switch, not a resume from suspend: a mobile OS that killed the DTLS
 * transport while the tab was hidden has taken longer than that. Listeners
 * that cost nothing to run on a short switch may ignore it; listeners that
 * would disturb a live connection (dropping a private channel, reopening a
 * long-lived fetch) should use {@link isResumeFromSuspend} to skip it.
 */
export const BRIEF_SWITCH_HIDDEN_MS = 10_000;

/**
 * `true` when `ctx` reflects a real suspend/background rather than a brief
 * same-tab visibility blip. Use it from listeners that would otherwise tear
 * down a healthy connection on every tab-away-and-back.
 */
export function isResumeFromSuspend(ctx: ResumeContext): boolean {
  if (ctx.kind !== "visibilitychange") return true;
  return (ctx.hiddenMs ?? 0) >= BRIEF_SWITCH_HIDDEN_MS;
}

type Listener = (ctx: ResumeContext) => void;

const listeners = new Set<Listener>();
let initialized = false;
let hiddenSince: number | null = null;

function fire(kind: ResumeKind) {
  const hiddenMs = hiddenSince !== null ? Date.now() - hiddenSince : null;
  hiddenSince = null;
  const ctx: ResumeContext = { kind, hiddenMs };
  for (const listener of [...listeners]) {
    try {
      listener(ctx);
    } catch {
      // Ignore: a resume listener's job is to re-establish a transport. If it
      // throws, the next resume (or the next poll) will try again.
    }
  }
}

function init() {
  if (initialized) return;
  if (typeof document === "undefined" || typeof window === "undefined") return;
  initialized = true;
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") {
      if (hiddenSince === null) hiddenSince = Date.now();
    } else if (document.visibilityState === "visible") {
      fire("visibilitychange");
    }
  });
  window.addEventListener("pageshow", (event) => {
    // A back-forward cache restore reuses this page's JS state; the transports
    // it held before the navigation are gone. `persisted` distinguishes that
    // from an ordinary load.
    if ((event as PageTransitionEvent).persisted) fire("pageshow");
  });
  window.addEventListener("online", () => fire("online"));
  // Page Lifecycle API: the browser signals a tab that was frozen is now
  // running again. Not every browser ships this yet; the listeners above cover
  // the rest. The cast keeps TypeScript happy on the lib.dom.d.ts versions
  // that don't yet type this event.
  window.addEventListener("resume", (() => fire("resume")) as EventListener);
}

/**
 * Subscribe to resume signals. Returns an unsubscribe function; call it when
 * the owner unmounts so the listener is not retained across renders.
 */
export function onResume(listener: Listener): () => void {
  init();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
