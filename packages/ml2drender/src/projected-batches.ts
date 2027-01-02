import { diffFeatures, type FeatureSet } from './feature-set.ts';
import { indexedCollections, sameValue, type StyleEdit } from './snapshot.ts';
import { vertexMoves } from './vertex-moves.ts';

/** Untiled features for a GeoJSON source. Coordinates are east, north in the
 * declared CRS. Use FeatureSet.data for incremental updates and undo. */
export interface ProjectedBatch {
  readonly projjson: object;
  /** Points, lines and polygons (including multi geometries) with unique string or safe integer IDs. */
  readonly data: FeatureSet['data'];
}

export type ProjectedBatches = Readonly<Record<string, ProjectedBatch>>;

export function checkBatches(batches: ProjectedBatches, projjson?: object): void {
  if (!batches || typeof batches !== 'object' || Array.isArray(batches)) throw new TypeError('Expected projectedBatches by source ID');
  for (const [id, batch] of Object.entries(batches)) {
    if (!id || batch?.data?.type !== 'FeatureCollection'
      || (!indexedCollections.has(batch.data) && !Array.isArray(batch.data.features))) {
      throw new TypeError(`Expected a projected FeatureCollection for ${id}`);
    }
    if (!projjson || !sameValue(batch.projjson, projjson)) throw new TypeError(`Projected batch ${id} requires its own CRS`);
  }
}

type Installed = { batch: ProjectedBatch; revision: number };
type Send = (json: string) => number;
const installed = new WeakMap<object, Map<string, Installed>>();

// A style replacement can retain some attached sources and recreate others.
// Keep their names for detach, but never patch a previous generation.
export function invalidateBatches(core: object, edits?: readonly StyleEdit[]): void {
  const entries = installed.get(core);
  if (!entries) return;
  if (!edits) {
    for (const entry of entries.values()) entry.revision = 0;
    return;
  }
  for (const edit of edits) {
    if (edit.type === 'remove-source') entries.delete(edit.id);
    if (edit.type === 'update-source-data') {
      const entry = entries.get(edit.id);
      if (entry) entry.revision = 0;
    }
  }
}

function replace(source: string, batch: ProjectedBatch, send: Send): number {
  const set = indexedCollections.get(batch.data);
  const features = set ? set.features() : batch.data.features;
  send(JSON.stringify({ source, part: 'begin', crs: JSON.stringify(batch.projjson) }));
  try {
    const page = [];
    for (const row of features) {
      page.push(row);
      if (page.length === 1024) {
        send(JSON.stringify({ source, part: 'append', features: page }));
        page.length = 0;
      }
    }
    if (page.length) send(JSON.stringify({ source, part: 'append', features: page }));
    return send(JSON.stringify({ source, part: 'commit' }));
  } catch (error) {
    // A host serialization failure can leave an unfinished import.
    if (!(error instanceof WebAssembly.RuntimeError)) send(JSON.stringify({ source, part: 'abort' }));
    throw error;
  }
}

/** An edit of the installed features. Of one that only changed its shape, send the moved vertices. */
function edit(before: FeatureSet['data'], after: FeatureSet['data']) {
  const left = indexedCollections.get(before), right = indexedCollections.get(after);
  if (!left || !right) return;
  const replaced: Parameters<typeof diffFeatures>[2] = new Map();
  const change = diffFeatures(right, left, replaced);
  if (change.kind !== 'patch') return;
  const upsert: object[] = [], move: unknown[][] = [];
  for (const row of change.upsert) {
    const previous = replaced.get(row);
    const moved = previous && vertexMoves(previous, row);
    if (!moved) upsert.push(row);
    else for (const [path, vertex, [x, y]] of moved) move.push([String(row.id), path, vertex, x, y]);
  }
  return { upsert, ...(move.length && { move }), remove: change.remove };
}

// Each core has its own revision clock. Reapply the complete declaration before
// every resource round, including when two independent renders share one core.
export function syncBatches(core: object, batches: ProjectedBatches | undefined, send: Send): void {
  let current = installed.get(core);
  if (!current) {
    if (!batches) return;
    installed.set(core, current = new Map());
  }
  for (const source of current.keys()) {
    if (batches && Object.hasOwn(batches, source)) continue;
    send(JSON.stringify({ source, part: 'detach' }));
    current.delete(source);
  }
  if (!batches) return;
  for (const [source, batch] of Object.entries(batches)) {
    const prior = current.get(source);
    const reusable = prior?.revision && sameValue(prior.batch.projjson, batch.projjson);
    if (reusable && prior.batch.data === batch.data) continue;
    const diff = reusable ? edit(prior.batch.data, batch.data) : undefined;
    const revision = diff && prior
      ? send(JSON.stringify({ source, base: prior.revision, ...diff }))
      : replace(source, batch, send);
    current.set(source, { batch, revision });
  }
}
