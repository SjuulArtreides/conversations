import { expect, it } from "vitest";
import fixtures from "./fixtures/account-chain-v1.json";
import { membership, type ChainPin } from "./accountChain";

const records: Record<string, string> = fixtures.records;
it.each(fixtures.cases)("$name", async (test) => {
  const history = test.history.map((id) =>
    Uint8Array.from(records[id].match(/../g)!, (pair) => parseInt(pair, 16)),
  );
  const result = membership(test.pin as ChainPin, history, test.key);
  if (test.error) await expect(result).rejects.toThrow(test.error);
  else
    await expect(result).resolves.toEqual({
      head: test.head,
      member: test.member,
    });
});
