import { beforeEach, describe, expect, it } from "vitest";
import { activeHost, pairHost, unpairHost } from "./hostPairing";
import {
  removeSharedHost,
  saveSharedHost,
  setSharedHostAuthMode,
  sharedHost,
  sharedHosts,
} from "./sharedHosts";
import { makeTestHost } from "./testHost";

describe("sharedHosts", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("saves colleagues' hosts separately without touching personal hosts or activeHost", async () => {
    const own = await makeTestHost();
    const colleague = await makeTestHost();
    await pairHost(own.descriptor, "My MacBook");

    const saved = await saveSharedHost(colleague.descriptor, {
      ownerEmail: "sjuul@arrakis.tech",
    });
    expect(saved.id).toBe(colleague.id);
    expect(saved.key).toBe(colleague.key);
    expect(saved.label).toBe("sjuul@arrakis.tech's host");
    expect(saved.authMode).toBe("browser-key");

    expect(sharedHosts()).toHaveLength(1);
    expect(sharedHost(colleague.id)?.ownerEmail).toBe("sjuul@arrakis.tech");
    // Personal active host is completely untouched.
    expect(activeHost()?.id).toBe(own.id);
    expect(activeHost()?.label).toBe("My MacBook");

    setSharedHostAuthMode(colleague.id, "passkey");
    expect(sharedHost(colleague.id)?.authMode).toBe("passkey");

    removeSharedHost(colleague.id);
    expect(sharedHosts()).toHaveLength(0);
    expect(sharedHost(colleague.id)).toBeNull();
    unpairHost(own.id);
  });

  it("does not overwrite existing ownerEmail, label, or passkey authMode on repeat save", async () => {
    const colleague = await makeTestHost();
    await saveSharedHost(colleague.descriptor, {
      ownerEmail: "sjuul@arrakis.tech",
      authMode: "passkey",
    });
    const updated = await saveSharedHost(colleague.descriptor, {
      ownerEmail: "spoofed@evil.example",
      label: "Spoofed Host",
      authMode: "browser-key",
    });
    expect(updated.ownerEmail).toBe("sjuul@arrakis.tech");
    expect(updated.label).toBe("sjuul@arrakis.tech's host");
    expect(updated.authMode).toBe("passkey");
  });
});
