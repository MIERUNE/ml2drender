import type { ProjectedBatch } from './batches.ts';

export interface BatchVersion {
  crs: string;
  batch: ProjectedBatch;
  revision: number;
}

export type BatchVersions = Map<string, BatchVersion>;

const CHUNK_SIZE = 512;

/**
 * Synchronize projected batches onto a live renderer core (Wasm or Node-API).
 *
 * The revision belongs to the live core: a frame may have skipped any number of
 * declarations, so diff against what that core actually received. Sources that
 * are no longer present (or when rendering without a projected CRS) are detached
 * so reused cores never retain stale batches.
 */
export function syncBatches(
  versions: BatchVersions,
  send: (json: string) => number,
  crs: string | undefined,
  batches: ReadonlyMap<string, ProjectedBatch> | undefined,
): void {
  for (const source of [...versions.keys()]) {
    if (!crs || !batches?.has(source)) {
      send(JSON.stringify({ source, part: 'remove' }));
      versions.delete(source);
    }
  }
  if (!crs || !batches?.size) return;

  for (const [source, batch] of batches) {
    const old = versions.get(source);
    if (old?.batch === batch && old.crs === crs) continue;
    const write = (message: object) => send(JSON.stringify({ source, ...message }));
    const rows = batch.features;
    let upsert: ProjectedBatch['features'] | undefined;
    if (old?.crs === crs && rows.length === old.batch.features.length
      && rows.every((f, i) => f.id === old.batch.features[i].id)) {
      upsert = rows.filter((f, i) => f !== old.batch.features[i]);
    }
    let revision: number;
    if (old && upsert && upsert.length <= CHUNK_SIZE) {
      revision = upsert.length ? write({ base: old.revision, upsert }) : old.revision;
    } else if (rows.length <= CHUNK_SIZE) {
      revision = write({ crs, features: rows });
    } else {
      write({ crs, part: 'begin' });
      for (let i = 0; i < rows.length; i += CHUNK_SIZE) {
        write({ part: 'append', features: rows.slice(i, i + CHUNK_SIZE) });
      }
      revision = write({ part: 'commit' });
    }
    versions.set(source, { crs, batch, revision });
  }
}
