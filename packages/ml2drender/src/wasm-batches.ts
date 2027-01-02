import type { ProjectedBatch } from './batches.ts';
import type { WasmExports } from './wasm-bridge.ts';
import type { Core } from './wasm-resources.ts';
import { check, withOutput, withText } from './wasm-memory.ts';

export interface BatchVersion {
  crs: string;
  batch: ProjectedBatch;
  revision: number;
}

// The Wasm revision belongs to the live core. A frame may have skipped any
// number of declarations, so compare with what that core actually received.
export function syncBatches(w: WasmExports, core: Core, crs: string, batches: ReadonlyMap<string, ProjectedBatch>) {
  const send = w.renderer_gpu_batch;
  if (!send) throw new Error('The WebGPU module lacks projected batches');
  const versions = core.batchVersions ??= new Map();
  for (const [source, batch] of batches) {
    const old = versions.get(source);
    if (old?.batch === batch && old.crs === crs) continue;
    const write = (message: object) => {
      check(w, withText(w, JSON.stringify({ source, ...message }), (ptr, len) => send(core.handle, ptr, len)));
      return withOutput(w, bytes => new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0, true));
    };
    const rows = batch.features;
    let upsert: ProjectedBatch['features'] | undefined;
    if (old?.crs === crs && rows.length === old.batch.features.length
        && rows.every((f, i) => f.id === old.batch.features[i].id)) {
      upsert = rows.filter((f, i) => f !== old.batch.features[i]);
    }
    let revision: number;
    if (old && upsert && upsert.length <= 512) {
      revision = upsert.length ? write({ base: old.revision, upsert }) : old.revision;
    } else if (rows.length <= 512) {
      revision = write({ crs, features: rows });
    } else {
      write({ crs, part: 'begin' });
      for (let i = 0; i < rows.length; i += 512) write({ part: 'append', features: rows.slice(i, i + 512) });
      revision = write({ part: 'commit' });
    }
    versions.set(source, { crs, batch, revision });
  }
}
