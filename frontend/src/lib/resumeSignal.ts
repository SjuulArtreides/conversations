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
 */

type Listener = () => void;

const listeners = new Set<Listener>();
let initialized = false;

function fire() {
  for (const listener of [...listeners]) {
    try {
      listener();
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
    if (document.visibilityState === "visible") fire();
  });
  window.addEventListener("pageshow", (event) => {
    // A back-forward cache restore reuses this page's JS state; the transports
    // it held before the navigation are gone. `persisted` distinguishes that
    // from an ordinary load.
    if ((event as PageTransitionEvent).persisted) fire();
  });
  window.addEventListener("online", fire);
  // Page Lifecycle API: the browser signals a tab that was frozen is now
  // running again. Not every browser ships this yet; the listeners above cover
  // the rest. The cast keeps TypeScript happy on the lib.dom.d.ts versions
  // that don't yet type this event.
  window.addEventListener("resume", fire as EventListener);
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

/** Test-only: trigger the resume signal without dispatching a DOM event. */
export function __fireResumeForTest(): void {
  fire();
}
