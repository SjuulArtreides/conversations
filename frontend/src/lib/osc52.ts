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
  const bytes = Uint8Array.from(binary, (char) => char.charCodeAt(0));
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}
