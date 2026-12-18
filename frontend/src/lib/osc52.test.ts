import { describe, expect, it } from "vitest";
import {
  copyPreview,
  createOsc52Tracker,
  decodeOsc52,
  OSC52_MAX_BYTES,
  readClipboardGrant,
  saveClipboardGrant,
} from "./osc52";

const encode = (text: string) =>
  btoa(String.fromCharCode(...new TextEncoder().encode(text)));

describe("decodeOsc52", () => {
  it("decodes UTF-8 text for the clipboard selection", () => {
    expect(decodeOsc52(`c;${encode("héllo\nwörld 🙂")}`)).toBe(
      "héllo\nwörld 🙂",
    );
  });

  it("accepts the selection forms tmux, OpenTUI and Neovim send", () => {
    expect(decodeOsc52(`;${encode("a")}`)).toBe("a");
    expect(decodeOsc52(`pc;${encode("b")}`)).toBe("b");
    expect(decodeOsc52(`s0;${encode("c")}`)).toBe("c");
  });

  it("never treats a clipboard read or clear as a copy", () => {
    expect(decodeOsc52("c;?")).toBeNull();
    expect(decodeOsc52("c;")).toBeNull();
  });

  it("rejects malformed payloads", () => {
    expect(decodeOsc52(encode("no selection"))).toBeNull();
    expect(decodeOsc52(`x;${encode("bad selection")}`)).toBeNull();
    expect(decodeOsc52("c;not base64!")).toBeNull();
    expect(decodeOsc52(`c;${btoa("\xff\xfe")}`)).toBeNull();
  });

  it("rejects a payload larger than the clipboard limit", () => {
    expect(decodeOsc52(`c;${btoa("a".repeat(OSC52_MAX_BYTES))}`)).toBe(
      "a".repeat(OSC52_MAX_BYTES),
    );
    for (const extra of [1, 2, 3]) {
      expect(
        decodeOsc52(`c;${btoa("a".repeat(OSC52_MAX_BYTES + extra))}`),
      ).toBeNull();
    }
  });
});

describe("createOsc52Tracker", () => {
  const bytes = (text: string) => new TextEncoder().encode(text);

  it("reports a copy left open across writes until it ends", () => {
    const tracker = createOsc52Tracker();
    expect(tracker.feed(bytes("text \x1b]52;c;b2"))).toBe(true);
    expect(tracker.feed(bytes("xk"))).toBe(true);
    expect(tracker.feed(bytes("\x07more"))).toBe(false);
  });

  it("treats ST, CAN and a new escape as the end of the copy", () => {
    for (const end of ["\x1b\\", "\x18", "\x1b[0m"]) {
      const tracker = createOsc52Tracker();
      tracker.feed(bytes("\x1b]52;c;b2xk"));
      expect(tracker.feed(bytes(end))).toBe(false);
    }
  });

  it("ignores other OSC sequences", () => {
    const tracker = createOsc52Tracker();
    expect(tracker.feed(bytes("\x1b]8;;https://example.com"))).toBe(false);
    expect(tracker.feed(bytes("\x07\x1b]5"))).toBe(true);
    expect(tracker.feed(bytes("3;"))).toBe(false);
  });
});

describe("clipboard grants", () => {
  it("remembers allow and block per session", () => {
    expect(readClipboardGrant("s-grant-a")).toBeNull();
    saveClipboardGrant("s-grant-a", "allow");
    saveClipboardGrant("s-grant-b", "block");
    expect(readClipboardGrant("s-grant-a")).toBe("allow");
    expect(readClipboardGrant("s-grant-b")).toBe("block");
    localStorage.removeItem("conversationsClipboardGrant:s-grant-a");
    localStorage.removeItem("conversationsClipboardGrant:s-grant-b");
  });

  it("previews copied text on one line", () => {
    expect(copyPreview("  echo hi\n\tdone ")).toBe("echo hi done");
    expect(copyPreview("x".repeat(100), 10)).toBe(`${"x".repeat(9)}…`);
  });
});
