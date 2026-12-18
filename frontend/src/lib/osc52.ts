/**
 * OSC 52 ("set clipboard") support for the live terminal.
 *
 * A TUI on the host (OpenCode, Claude Code, tmux, Neovim) copies a mouse or
 * keyboard selection by writing `ESC ] 52 ; <selection> ; <base64> BEL`. On the
 * machine that runs the browser it could also use `pbcopy`; on another host the
 * escape sequence is the only path to the browser's clipboard, and xterm.js
 * drops it unless a handler is registered.
 */

/** Largest decoded payload we put on the clipboard (matches xterm's addon). */
export const OSC52_MAX_BYTES = 1024 * 1024;

const SELECTION = /^[cpqs0-7]*$/;
const BASE64 = /^[A-Za-z0-9+/]*={0,2}$/;

/**
 * The text an OSC 52 payload (`<selection>;<base64>`, as xterm passes it to an
 * OSC handler) asks to copy, or `null` for anything that is not a copy: a
 * clipboard read (`?`), a clear (empty data), malformed base64, invalid UTF-8,
 * or a payload over {@link OSC52_MAX_BYTES}.
 */
export function decodeOsc52(data: string): string | null {
  const separator = data.indexOf(";");
  if (separator < 0) return null;
  const selection = data.slice(0, separator);
  const encoded = data.slice(separator + 1).replace(/\s/g, "");
  if (!SELECTION.test(selection)) return null;
  if (!encoded || encoded === "?") return null;
  if (encoded.length > Math.ceil(OSC52_MAX_BYTES / 3) * 4) return null;
  if (!BASE64.test(encoded)) return null;
  let binary: string;
  try {
    binary = atob(encoded);
  } catch {
    return null;
  }
  if (binary.length > OSC52_MAX_BYTES) return null;
  const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0));
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}

const ESC = 0x1b;
const BEL = 0x07;
const CAN = 0x18;
const SUB = 0x1a;
const OSC52_PREFIX = "52;";

/**
 * Follows a byte stream far enough to say whether it currently stops inside
 * an OSC 52 sequence. xterm keeps parser state across writes, so a copy that
 * starts in replayed history and ends in the first live frame would otherwise
 * be reported as a live copy.
 */
export function createOsc52Tracker() {
  let state: "ground" | "escape" | "osc" | "osc-escape" = "ground";
  let prefix = "";
  const inCopy = () =>
    (state === "osc" || state === "osc-escape") &&
    (OSC52_PREFIX.startsWith(prefix) || prefix.startsWith(OSC52_PREFIX));
  return {
    /** Feed the next bytes; returns whether they stop inside an OSC 52. */
    feed(bytes: Uint8Array): boolean {
      for (const byte of bytes) {
        if (state === "osc" || state === "osc-escape") {
          if (byte === BEL || byte === CAN || byte === SUB) {
            state = "ground";
          } else if (state === "osc-escape") {
            // `ESC \` ends the string; any other escape aborts it and may
            // begin the next sequence.
            state = byte === 0x5d ? "osc" : "ground";
            prefix = "";
          } else if (byte === ESC) {
            state = "osc-escape";
          } else if (prefix.length < OSC52_PREFIX.length) {
            prefix += String.fromCharCode(byte);
          }
        } else if (state === "escape") {
          state = byte === 0x5d ? "osc" : byte === ESC ? "escape" : "ground";
          prefix = "";
        } else if (byte === ESC) {
          state = "escape";
        }
      }
      return inCopy();
    },
    reset() {
      state = "ground";
      prefix = "";
    },
  };
}

export type ClipboardGrant = "allow" | "block";

const GRANT_KEY = "conversationsClipboardGrant:";

/** The viewer's remembered answer to "may this session copy?", if any. */
export function readClipboardGrant(sessionId: string): ClipboardGrant | null {
  try {
    const value = localStorage.getItem(GRANT_KEY + sessionId);
    return value === "allow" || value === "block" ? value : null;
  } catch {
    return null;
  }
}

/** Remember the viewer's answer for this session in this browser. */
export function saveClipboardGrant(sessionId: string, grant: ClipboardGrant) {
  try {
    localStorage.setItem(GRANT_KEY + sessionId, grant);
  } catch {
    // Storage unavailable: the prompt simply returns on the next copy.
  }
}

/** A one-line preview of copied text for the permission prompt. */
export function copyPreview(text: string, max = 80): string {
  const line = text.replace(/\s+/g, " ").trim();
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}
