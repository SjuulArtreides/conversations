import type { Terminal } from "@xterm/xterm";

/**
 * Vertical drag (CSS px) that makes one synthetic wheel notch on touch. About
 * one terminal row at the phone target font, so a drag tracks the content
 * roughly 1:1.
 */
const TOUCH_SCROLL_STEP_PX = 20;
/**
 * Cap on the notches a single `touchmove` may emit. A fast flick reports a large
 * jump; each notch can become a mouse report on the session's input channel, so
 * bound the burst rather than letting one event fan out unboundedly.
 */
const TOUCH_SCROLL_MAX_NOTCHES_PER_MOVE = 8;
/**
 * Touch momentum uses the recent finger velocity, then eases it out over about
 * a second. Speeds are CSS px/ms: 2 px/ms is already a quick phone flick.
 */
const TOUCH_SCROLL_MAX_SPEED_PX_MS = 2;
const TOUCH_SCROLL_MOMENTUM_DECAY_MS = 240;
const TOUCH_SCROLL_MOMENTUM_STOP_SPEED_PX_MS = 0.04;
/** A pause before release means the user placed the content deliberately. */
const TOUCH_SCROLL_MOMENTUM_STALE_MS = 80;
/** Do not turn a resumed/backgrounded animation frame into one giant jump. */
const TOUCH_SCROLL_MOMENTUM_MAX_FRAME_GAP_MS = 100;
const TOUCH_SCROLL_WHEEL_INTERVAL_MS = 16;

/** Collect one batch of xterm's synchronous wheel output, including legacy
 * mouse reports (which xterm emits as binary strings). */
export function touchWheelInput(
  term: Terminal,
  lines: number,
  clientX: number,
  clientY: number,
): Uint8Array {
  const element = term.element;
  if (!element) return new Uint8Array();
  const bytes: number[] = [];
  const encoder = new TextEncoder();
  const text = term.onData((data) => bytes.push(...encoder.encode(data)));
  const binary = term.onBinary?.((data) => {
    for (let i = 0; i < data.length; i++) bytes.push(data.charCodeAt(i));
  });
  const disableStdin = term.options.disableStdin;
  term.options.disableStdin = false;
  try {
    for (let i = 0; i < Math.abs(lines); i++) {
      element.dispatchEvent(
        new WheelEvent("wheel", {
          clientX,
          clientY,
          deltaY: Math.sign(lines),
          deltaMode: WheelEvent.DOM_DELTA_LINE,
          bubbles: true,
          cancelable: true,
        }),
      );
    }
  } finally {
    term.options.disableStdin = disableStdin;
    text.dispose();
    binary?.dispose();
  }
  return Uint8Array.from(bytes);
}

export function bindTerminalTouchScroll(
  box: HTMLElement,
  {
    terminal,
    canPan,
    canSend,
    wheel,
    onScrollGesture,
  }: {
    terminal: () => Terminal | null;
    canPan: () => boolean;
    canSend: () => boolean;
    wheel: (term: Terminal, lines: number, x: number, y: number) => void;
    onScrollGesture: (scrolled: boolean) => void;
  },
): () => void {
  let lastY: number | null = null;
  let resumeOnMove = false;
  let x = 0;
  let touchY = 0;
  let startX = 0;
  let nextWheelAt = 0;
  let startY = 0;
  let carry = 0;
  let velocity = 0;
  let lastMoveAt = 0;
  let lastFrameAt = 0;
  let momentumFrame: number | null = null;
  // Which way this gesture went, decided once (see below). "x" is the
  // browser's to pan; "y" is ours.
  let axis: "x" | "y" | null = null;

  const stopMomentum = () => {
    if (momentumFrame !== null) cancelAnimationFrame(momentumFrame);
    momentumFrame = null;
    velocity = 0;
    lastFrameAt = 0;
    carry = 0;
  };

  const applyScrollDelta = (dy: number, now: number) => {
    const term = terminal();
    if (!term || dy === 0) return;

    // An oversized grid: pan the box to the rows below the fold first, and
    // hand on whatever the pan couldn't consume — at either edge the box
    // clamps, and the rest of the drag belongs to the terminal.
    let remaining = dy;
    if (canPan() && box.scrollHeight > box.clientHeight + 1) {
      const before = box.scrollTop;
      box.scrollTop = before - remaining;
      remaining -= before - box.scrollTop;
      if (remaining === 0) return;
    }

    carry += remaining;
    const mode = term.modes?.mouseTrackingMode;
    const remote =
      term.buffer.active.type === "alternate" ||
      mode === "vt200" || mode === "drag" || mode === "any";
    const lines = Math.trunc(carry / TOUCH_SCROLL_STEP_PX);
    if (!lines) return;
    const count = Math.min(Math.abs(lines), TOUCH_SCROLL_MAX_NOTCHES_PER_MOVE);
    if (!remote) {
      carry -= Math.sign(lines) * count * TOUCH_SCROLL_STEP_PX;
      for (let i = 0; i < count; i++) {
        term.scrollLines(-Math.sign(lines));
      }
      return;
    }
    if (!canSend()) {
      carry = 0;
      return;
    }
    if (now < nextWheelAt) {
      // Keep at most one batch pending between sends.
      carry =
        Math.sign(lines) * count * TOUCH_SCROLL_STEP_PX +
        (carry % TOUCH_SCROLL_STEP_PX);
      return;
    }
    carry %= TOUCH_SCROLL_STEP_PX;
    nextWheelAt = now + TOUCH_SCROLL_WHEEL_INTERVAL_MS;
    wheel(term, -Math.sign(lines) * count, x, touchY);
  };

  const glide = (frameAt: number) => {
    momentumFrame = null;
    if (!terminal()) {
      stopMomentum();
      return;
    }

    const elapsed = frameAt - lastFrameAt;
    if (elapsed <= 0) {
      momentumFrame = requestAnimationFrame(glide);
      return;
    }
    if (elapsed > TOUCH_SCROLL_MOMENTUM_MAX_FRAME_GAP_MS) {
      stopMomentum();
      return;
    }
    lastFrameAt = frameAt;

    const nextVelocity =
      velocity * Math.exp(-elapsed / TOUCH_SCROLL_MOMENTUM_DECAY_MS);
    // Integrate the decay across this frame, avoiding an initial speed-up or
    // a lurch near the tail.
    applyScrollDelta(((velocity + nextVelocity) / 2) * elapsed, frameAt);
    velocity = nextVelocity;

    if (Math.abs(velocity) < TOUCH_SCROLL_MOMENTUM_STOP_SPEED_PX_MS) {
      stopMomentum();
      return;
    }
    momentumFrame = requestAnimationFrame(glide);
  };

  const resetGesture = () => {
    lastY = null;
    stopMomentum();
  };

  const interruptGesture = () => {
    resumeOnMove = true;
    resetGesture();
  };

  const anchorTouch = (touch: Touch) => {
    resumeOnMove = false;
    axis = null;
    x = startX = touch.clientX;
    lastY = startY = touchY = touch.clientY;
    lastMoveAt = performance.now();
  };

  // A second touch can start outside the box without producing a two-touch
  // move inside it. Invalidate the drag as soon as that finger lands.
  const onDocumentTouchStart = (e: TouchEvent) => {
    if (e.touches.length !== 1) interruptGesture();
  };

  const onTouchStart = (e: TouchEvent) => {
    onScrollGesture(false);
    if (e.touches.length !== 1) return;
    stopMomentum();
    anchorTouch(e.touches[0]);
  };

  const onTouchMove = (e: TouchEvent) => {
    if (e.touches.length !== 1) {
      interruptGesture();
      return;
    }
    if (!terminal()) return;
    if (e.defaultPrevented) {
      resumeOnMove = false;
      resetGesture();
      return;
    }
    if (lastY == null) {
      if (resumeOnMove) anchorTouch(e.touches[0]);
      return;
    }

    x = e.touches[0].clientX;
    const y = (touchY = e.touches[0].clientY);
    const dy = y - lastY;
    lastY = y;

    // Pick the axis on the FIRST move that has any delta, and keep it for the
    // rest of the gesture. There is no room for an "undecided" window:
    // cancelling a move stops the browser from ever scrolling this gesture,
    // and NOT cancelling lets it start one we can no longer take back. Ties
    // (and a purely vertical drag, which reports no horizontal delta) go to
    // us — vertical is the gesture this exists for.
    if (axis === null) {
      const totalX = Math.abs(x - startX);
      const totalY = Math.abs(y - startY);
      if (totalX === 0 && totalY === 0) return;
      axis = totalX > totalY ? "x" : "y";
    }
    // Sideways: leave it to `touch-action: pan-x` so a grid wider than the
    // screen can still be panned.
    if (axis === "x") return;

    // Ours from here: claim it even before the drag adds up to a notch.
    if (e.cancelable) e.preventDefault();
    if (dy === 0) return;
    onScrollGesture(true);

    const now = performance.now();
    const elapsed = now - lastMoveAt;
    if (elapsed > 0 && elapsed <= TOUCH_SCROLL_MOMENTUM_STALE_MS) {
      const sampled = Math.max(
        -TOUCH_SCROLL_MAX_SPEED_PX_MS,
        Math.min(TOUCH_SCROLL_MAX_SPEED_PX_MS, dy / elapsed),
      );
      // Favor the fresh movement but smooth timing noise between touch events.
      velocity = velocity * 0.35 + sampled * 0.65;
    } else {
      velocity = 0;
    }
    lastMoveAt = now;

    applyScrollDelta(dy, now);
  };

  const onTouchEnd = (e: TouchEvent) => {
    if (e.touches.length !== 0) {
      interruptGesture();
      return;
    }
    resumeOnMove = false;
    if (lastY == null) return;
    lastY = null;
    const fresh =
      performance.now() - lastMoveAt <= TOUCH_SCROLL_MOMENTUM_STALE_MS;
    if (
      axis === "y" &&
      fresh &&
      Math.abs(velocity) >= TOUCH_SCROLL_MOMENTUM_STOP_SPEED_PX_MS
    ) {
      lastFrameAt = performance.now();
      momentumFrame = requestAnimationFrame(glide);
    } else {
      stopMomentum();
    }
  };

  const doc = box.ownerDocument;
  doc.addEventListener("touchstart", onDocumentTouchStart, {
    capture: true,
    passive: true,
  });
  box.addEventListener("touchstart", onTouchStart, { passive: true });
  box.addEventListener("touchmove", onTouchMove, { passive: false });
  box.addEventListener("touchend", onTouchEnd, { passive: true });
  box.addEventListener("touchcancel", interruptGesture, { passive: true });
  return () => {
    stopMomentum();
    doc.removeEventListener("touchstart", onDocumentTouchStart, true);
    box.removeEventListener("touchstart", onTouchStart);
    box.removeEventListener("touchmove", onTouchMove);
    box.removeEventListener("touchend", onTouchEnd);
    box.removeEventListener("touchcancel", interruptGesture);
  };
}
