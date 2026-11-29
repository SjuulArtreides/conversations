// Offline verifier. The caller supplies the independently authenticated pin.
import { decode, encode } from "cborg";

const domain = "conversations.chain.v1/";
const toHex = (bytes: Uint8Array) =>
  Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");

function canonical(bytes: Uint8Array): unknown {
  let value: unknown;
  try {
    value = decode(bytes);
    if (toHex(encode(value)) === toHex(bytes)) return value;
  } catch {
    /* Invalid CBOR. */
  }
  throw new Error("Encoding");
}

async function publicKey(raw: string) {
  if (!/^04[0-9a-f]{128}$/.test(raw)) throw new Error("Encoding");
  const bytes = Uint8Array.from(raw.match(/../g)!, (pair) =>
    parseInt(pair, 16),
  );
  try {
    return await crypto.subtle.importKey(
      "raw",
      bytes,
      { name: "ECDSA", namedCurve: "P-256" },
      false,
      ["verify"],
    );
  } catch {
    throw new Error("Encoding");
  }
}

async function check(key: CryptoKey, msg: Uint8Array, sig: Uint8Array) {
  if (
    sig.length !== 64 ||
    !(await crypto.subtle.verify(
      { name: "ECDSA", hash: "SHA-256" },
      key,
      Uint8Array.from(sig),
      Uint8Array.from(msg),
    ))
  )
    throw new Error("Signature");
}

export interface ChainPin {
  service: string;
  account: string;
  anchorKey: string;
  anchorHead: string;
  seen?: [number, string];
}

export async function membership(
  pin: ChainPin,
  records: Uint8Array[],
  key: string,
) {
  const active = new Set<string>();
  const parents = new Map<string, string>();
  const children = new Map<string, string[]>();
  let head = "",
    nonce = "",
    anchored = false,
    seenMatches = false;
  for (const [index, wire] of records.entries()) {
    if (wire.length > 8192) throw new Error("Encoding");
    const envelope = canonical(wire);
    if (
      !Array.isArray(envelope) ||
      envelope.length !== 3 ||
      !envelope.every((part) => part instanceof Uint8Array)
    )
      throw new Error("Encoding");
    const [body, sig, proof] = envelope;
    const fields = canonical(body);
    if (
      !Array.isArray(fields) ||
      fields.length !== 8 ||
      !fields.every((field, i) =>
        i === 4
          ? Number.isInteger(field) && field >= 0 && field <= 0xffffffff
          : typeof field === "string",
      )
    )
      throw new Error("Encoding");
    const [op, service, account, chainNonce, seq, parent, signer, target] =
      fields;
    if (
      !service ||
      !account ||
      service !== pin.service ||
      account !== pin.account
    )
      throw new Error("Context");
    if (seq !== index || parent !== head) throw new Error("Transition");
    const author = await publicKey(signer);
    const device = await publicKey(target);
    await check(author, body, sig);
    if (index === 0) {
      if (!/^[0-9a-f]{64}$/.test(chainNonce)) throw new Error("Encoding");
      nonce = chainNonce;
      if (op !== domain + "genesis" || signer !== target || proof.length)
        throw new Error("Transition");
      active.add(target);
    } else {
      if (chainNonce !== nonce || !active.has(signer))
        throw new Error("Transition");
      if (op === domain + "add" && !active.has(target) && !parents.has(target)) {
        await check(device, encode([domain + "possession", body]), proof);
        active.add(target);
        parents.set(target, signer);
        const siblings = children.get(signer) ?? [];
        siblings.push(target);
        children.set(signer, siblings);
      } else if (op === domain + "revoke" && !proof.length && active.has(target)) {
        let ancestor: string | undefined = target;
        while (ancestor !== signer) {
          if (ancestor === undefined) throw new Error("Transition");
          ancestor = parents.get(ancestor);
        }
        const pending: string[] = [target];
        while (pending.length) {
          const revoked = pending.pop()!;
          active.delete(revoked);
          for (const child of children.get(revoked) ?? []) pending.push(child);
          children.delete(revoked);
        }
      } else {
        throw new Error("Transition");
      }
    }
    head = toHex(
      new Uint8Array(
        await crypto.subtle.digest("SHA-256", Uint8Array.from(body)),
      ),
    );
    if (head === pin.anchorHead) anchored = active.has(pin.anchorKey);
    if (pin.seen?.[0] === seq) seenMatches = head === pin.seen?.[1];
  }
  if (!anchored) throw new Error("Anchor");
  if (pin.seen && records.length <= pin.seen[0]) throw new Error("Rollback");
  if (pin.seen && !seenMatches) throw new Error("Fork");
  return { head, member: active.has(key) };
}
