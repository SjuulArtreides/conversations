import { HostControlError, hostControl } from "./hostControl";
import { fromBase64Url } from "./hostAuth";
import type { MigrationManifest } from "./privateChannel";

export class MigrationResumeError extends Error {
  constructor(
    readonly destination: string,
    cause: unknown,
  ) {
    super(
      `The session was copied, but could not resume: ${cause instanceof Error ? cause.message : String(cause)}`,
    );
  }
}

export class MigrationCopyUncertainError extends Error {
  constructor(readonly destination: string, reason?: string) {
    super(
      (reason ? reason + " " : "") +
        "The destination did not confirm the final copy. A copy may exist there. Check the destination before migrating again.",
    );
  }
}

/** One snapshot, one destination identity. Never stops or modifies the source. */
export async function migrateSession(input: {
  sourceHost: string;
  sourceSession: string;
  destinationHost: string;
  cwd: string;
  onProgress?: (copied: number, total: number) => void;
}): Promise<string> {
  if (input.sourceHost === input.destinationHost)
    throw new Error("Choose a different destination host.");
  if (!input.cwd.trim()) throw new Error("Choose a destination folder.");
  const transfer = crypto.randomUUID();
  const destination = crypto.randomUUID();
  let offset = 0;
  let manifest: MigrationManifest | undefined;
  const [sourceWindow, destinationWindow] = await Promise.all([
    hostControl.migrationWindow(input.sourceHost),
    hostControl.migrationWindow(input.destinationHost),
  ]);
  const window = Math.min(sourceWindow, destinationWindow);
  if (window > 1) {
    await copyWindowed(input, transfer, destination, window);
    return resume(input.destinationHost, destination);
  }
  const read = (offset: number) =>
    hostControl
      .exportSessionChunk(
        input.sourceHost,
        input.sourceSession,
        transfer,
        offset,
      )
      // Observe read failures even if the overlapping destination write fails first.
      .then(
        (chunk) => ({ chunk }),
        (error: unknown) => ({ error }),
      );
  let pendingRead = read(offset);
  for (;;) {
    const result = await pendingRead;
    if ("error" in result) throw result.error;
    const { chunk } = result;
    if (manifest && JSON.stringify(manifest) !== JSON.stringify(chunk.manifest))
      throw new Error("The source snapshot changed. Start migration again.");
    manifest = chunk.manifest;
    const size = fromBase64Url(chunk.b64).length;
    const end = offset + size;
    if (
      !size ||
      size > 6 * 1024 ||
      end > manifest.size ||
      (chunk.next !== null
        ? chunk.next !== end || end >= manifest.size
        : end !== manifest.size)
    )
      throw new Error("The host returned an incomplete migration snapshot.");
    // Read only one chunk ahead; destination writes remain strictly ordered.
    if (chunk.next !== null) pendingRead = read(chunk.next);
    let copied: boolean;
    try {
      copied = await hostControl.importSessionChunk(input.destinationHost, {
        transfer,
        destination,
        cwd: input.cwd.trim(),
        manifest,
        offset,
        b64: chunk.b64,
      });
    } catch (error) {
      if (error instanceof HostControlError && (error.code === "refused" || error.code === "failed"))
        throw error;
      if (chunk.next === null)
        throw new MigrationCopyUncertainError(
          destination,
          error instanceof Error ? error.message : undefined,
        );
      if (error instanceof HostControlError && (error.code === "transport" || error.code === "offline"))
        throw new Error(
          "The destination stopped responding while copying. Wait for it to come online and try again.",
          { cause: error },
        );
      throw error;
    }
    if (copied !== (chunk.next === null))
      throw new Error("The destination did not confirm the complete copy.");
    input.onProgress?.(end, manifest.size);
    if (copied) break;
    offset = end;
  }
  return resume(input.destinationHost, destination);
}

async function resume(host: string, destination: string): Promise<string> {
  try {
    await hostControl.reopenSession(destination, host);
  } catch (error) {
    throw new MigrationResumeError(destination, error);
  }
  return destination;
}

const CHUNK_BYTES = 6 * 1024;

async function copyWindowed(
  input: Parameters<typeof migrateSession>[0],
  transfer: string,
  destination: string,
  window: number,
) {
  const read = (offset: number) =>
    hostControl.exportSessionChunk(input.sourceHost, input.sourceSession, transfer, offset);
  const first = await read(0);
  const { manifest } = first;
  const manifestJson = JSON.stringify(manifest);
  const batchBytes = window * CHUNK_BYTES;
  const readBatch = async (offset: number) => {
    const end = Math.min(offset + batchBytes, manifest.size);
    const offsets = Array.from(
      { length: Math.ceil((end - offset) / CHUNK_BYTES) },
      (_, index) => offset + index * CHUNK_BYTES,
    );
    const chunks = await Promise.all(
      offsets.map((at) => at === 0 ? first : read(at)),
    );
    for (const [index, chunk] of chunks.entries()) {
      const next = Math.min(offsets[index] + CHUNK_BYTES, manifest.size);
      if (JSON.stringify(chunk.manifest) !== manifestJson)
        throw new Error("The source snapshot changed. Start migration again.");
      if (
        fromBase64Url(chunk.b64).length !== next - offsets[index] ||
        chunk.next !== (next === manifest.size ? null : next)
      )
        throw new Error("The host returned an incomplete migration snapshot.");
    }
    return { chunks, offsets, end };
  };
  const prefetch = (offset: number) => readBatch(offset).then(
    (batch) => ({ batch }),
    (error: unknown) => ({ error }),
  );
  let pending = prefetch(0);
  for (;;) {
    const received = await pending;
    if ("error" in received) throw received.error;
    const { chunks, offsets, end } = received.batch;
    if (end < manifest.size) pending = prefetch(end);
    // Any chunk can fill the last hole. Treat every lost reply in the final
    // window as uncertain unless a signed reply confirms the installation.
    const results = await Promise.allSettled(chunks.map((chunk, index) =>
      hostControl.importSessionChunk(input.destinationHost, {
        transfer, destination, cwd: input.cwd.trim(), manifest,
        offset: offsets[index], b64: chunk.b64,
      })));
    const copied = results.some(result => result.status === "fulfilled" && result.value);
    if (!copied) {
      const failure = results.find(result => result.status === "rejected");
      if (failure?.status === "rejected") {
        const error: unknown = failure.reason;
        if (error instanceof HostControlError && (error.code === "refused" || error.code === "failed"))
          throw error;
        if (end === manifest.size)
          throw new MigrationCopyUncertainError(destination, error instanceof Error ? error.message : undefined);
        throw new Error(
          "The destination stopped responding while copying. Wait for it to come online and try again.",
          { cause: error },
        );
      }
    }
    if (copied !== (end === manifest.size))
      throw new Error("The destination did not confirm the complete copy.");
    input.onProgress?.(end, manifest.size);
    if (copied) return;
  }
}
