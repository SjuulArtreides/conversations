import { describe, expect, it } from "vitest";
import { decodeOsc52, OSC52_MAX_BYTES } from "./osc52";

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
    expect(
      decodeOsc52(`c;${btoa("a".repeat(OSC52_MAX_BYTES + 3))}`),
    ).toBeNull();
  });
});
