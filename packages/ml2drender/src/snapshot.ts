import type { LayerEdit, StyleSpecification } from './api.ts';
import { diffFeatures, receivedJson, type FeatureSet } from './feature-set.ts';

type Fields = Record<string, unknown>;

// Read mutable JSON (including reactive proxies) now. Only compare against
// values we own. Reuse equal branches so the planner can skip entire layers.
export function capture(value: unknown, base?: unknown, immutable?: WeakMap<object, unknown>): unknown {
  return captureField(value, base, immutable);
}

function capturePrimitive(value: unknown): unknown {
  if (typeof value === 'number' && !Number.isFinite(value)) throw new TypeError('Expected a finite JSON number');
  if (typeof value === 'function' || typeof value === 'bigint' || typeof value === 'symbol') {
    throw new TypeError('Expected JSON data');
  }
  return value;
}

function captureField(value: unknown, base: unknown, immutable?: WeakMap<object, unknown>, identity?: 'id' | 'scope'): unknown {
  if (value === null || typeof value !== 'object') return capturePrimitive(value);
  if (value === base || (base !== undefined && immutable?.get(value) === base)) return base;
  const owned = captureObject(value, base, immutable, identity);
  immutable?.set(value, owned);
  return owned;
}

// For large arrays captured in immutable mode, remember the caller-owned array so
// subsequent shallow copies (e.g. `features.with(i, next)` or `slice()`) can skip
// per-element `WeakMap.get` lookups with a direct reference check.
const immutableArraySource = new WeakMap<readonly unknown[], readonly unknown[]>();

// A shared empty prototype lets V8 share shapes across GeoJSON rows. Keep the
// prototype chain free of inherited keys and setters, including __proto__.
const recordPrototype = Object.freeze(Object.create(null));

function captureRecord(
  value: Fields,
  base: unknown,
  immutable: WeakMap<object, unknown> | undefined,
  captureEntry: (key: string, field: unknown, prev: unknown) => unknown,
): Fields {
  const previous = base && typeof base === 'object' && !Array.isArray(base) ? base as Fields : undefined;
  let result: Fields | undefined = previous === undefined ? Object.create(recordPrototype) : undefined;
  let count = 0;
  let skipped: Set<string> | undefined;
  const materialize = (stopKey?: string): Fields => {
    const out: Fields = Object.create(recordPrototype);
    for (const prevKey in value) {
      if (prevKey === stopKey) break;
      if (!Object.hasOwn(value, prevKey) || skipped?.has(prevKey)) continue;
      out[prevKey] = previous![prevKey];
    }
    return out;
  };
  for (const key in value) {
    if (!Object.hasOwn(value, key)) continue;
    const field = value[key];
    if (field === undefined) {
      if (result === undefined) (skipped ??= new Set()).add(key);
      continue;
    }
    const prev = previous !== undefined && Object.hasOwn(previous, key) ? previous[key] : undefined;
    const item = captureEntry(key, field, prev);
    count++;
    if (result === undefined) {
      if (item !== prev || (prev === undefined && !Object.hasOwn(previous!, key))) {
        result = materialize(key);
        result[key] = item;
      }
    } else {
      result[key] = item;
    }
  }
  if (result !== undefined) return result;
  let prevCount = 0;
  for (const _ in previous!) prevCount++;
  return prevCount === count ? previous! : materialize();
}

/** Capture a style or overlay style object, reusing previously captured sources when
 * `reuseSource(id)` returns an owned source for a matching caller version token. */
export function captureStyle(
  value: unknown,
  base: unknown,
  reuseSource?: (id: string) => unknown,
  immutable?: WeakMap<object, unknown>,
): unknown {
  if (!reuseSource || !value || typeof value !== 'object' || Array.isArray(value)) {
    return capture(value, base, immutable);
  }
  if (value === base || (base !== undefined && immutable?.get(value) === base)) return base;
  let reusedAny = false;
  const owned = captureRecord(value as Fields, base, immutable, (key, field, prev) => {
    if (key === 'sources' && field && typeof field === 'object' && !Array.isArray(field)) {
      if (field === prev || (prev !== undefined && immutable?.get(field) === prev)) return prev;
      let reusedSource = false;
      const sources = captureRecord(field as Fields, prev, immutable, (id, src, prevSrc) => {
        const reused = reuseSource(id);
        if (reused !== undefined) {
          reusedSource = true;
          return reused;
        }
        return captureField(src, prevSrc, immutable);
      });
      if (reusedSource) reusedAny = true;
      else immutable?.set(field, sources);
      return sources;
    }
    const identity = key === 'layers' ? 'id' : undefined;
    return captureField(field, prev, immutable, identity);
  });
  if (!reusedAny) immutable?.set(value, owned);
  return owned;
}

/** Capture an immutable array whose length changed. Rows that survive in order are matched by
 * reference, so adding or removing a few rows does not need a table of all IDs. */
function captureResized(
  value: readonly unknown[],
  prevRaw: readonly unknown[],
  previous: readonly unknown[],
  immutable: WeakMap<object, unknown>,
  identity?: 'id' | 'scope',
): unknown[] {
  const idOf = (item: unknown) => identity && item && typeof item === 'object' ? (item as Fields)[identity] : undefined;
  const out: unknown[] = new Array(value.length);
  const skipped: unknown[] = [];
  let byId: Map<unknown, unknown> | undefined;
  let next = 0;
  let search = true;
  for (let i = 0; i < value.length; i++) {
    const raw = value[i] ?? null;
    if (next < prevRaw.length && raw === (prevRaw[next] ?? null)) {
      out[i] = previous[next++];
      continue;
    }
    const id = idOf(raw);
    if (next < previous.length && id !== undefined && id === idOf(previous[next])) {
      out[i] = capture(raw, previous[next++], immutable);
      continue;
    }
    // Look past removed rows. After one miss, leave the rest to the ID table.
    if (search && next < prevRaw.length) {
      const found = prevRaw.indexOf(raw, next);
      if (found >= 0) {
        while (next < found) skipped.push(previous[next++]);
        out[i] = previous[next++];
        continue;
      }
      search = false;
    }
    if (id !== undefined && !byId) {
      byId = new Map(skipped.map(item => [idOf(item), item]));
      for (let j = next; j < previous.length; j++) byId.set(idOf(previous[j]), previous[j]);
    }
    out[i] = capture(raw, id === undefined ? previous[i] : byId!.get(id), immutable);
  }
  return out;
}

// The array already remembers each raw row. During initial capture, avoid
// recording a second identity entry for every small object in that row.
// Keep expensive subtrees (e.g. a line's coordinates) reusable on edits.
function captureRows(value: readonly unknown[], immutable: WeakMap<object, unknown>): unknown[] {
  let visited = 0;
  function copy(raw: unknown): unknown {
    const start = visited++;
    if (raw === null || typeof raw !== 'object') return capturePrimitive(raw);
    const existing = immutable.get(raw);
    if (existing !== undefined) return existing;
    let owned: unknown;
    if (Array.isArray(raw)) {
      const out = new Array(raw.length);
      for (let i = 0; i < raw.length; i++) out[i] = copy(raw[i] ?? null);
      if (out.length >= 64) immutableArraySource.set(out, raw);
      owned = out;
    } else {
      const out: Fields = Object.create(recordPrototype);
      for (const key in raw) {
        if (!Object.hasOwn(raw, key)) continue;
        const item = (raw as Fields)[key];
        if (item !== undefined) out[key] = copy(item);
      }
      owned = out;
    }
    if (visited - start >= 64) immutable.set(raw, owned);
    return owned;
  }
  return copy(value) as unknown[];
}

function captureObject(value: object, base: unknown, immutable?: WeakMap<object, unknown>, identity?: 'id' | 'scope'): unknown {
  if (Array.isArray(value)) {
    const previous = Array.isArray(base) ? base : undefined;
    const sameLen = previous !== undefined && previous.length === value.length;
    const rawPrev = immutable && previous ? immutableArraySource.get(previous) : undefined;
    const prevRaw = rawPrev && immutable!.get(rawPrev) === previous ? rawPrev : undefined;
    if (prevRaw && !sameLen && prevRaw.length === previous!.length) {
      const out = captureResized(value, prevRaw, previous!, immutable!, identity);
      if (out.length >= 64) immutableArraySource.set(out, value);
      return out;
    }
    const prevRawLen = prevRaw?.length ?? 0;
    let byId: Map<string | number, unknown> | undefined;
    let copy: unknown[] | undefined = sameLen ? undefined : new Array(value.length);
    for (let i = 0; i < value.length; i++) {
      const raw = value[i] ?? null;
      if (i < prevRawLen && raw === (prevRaw![i] ?? null)) {
        if (!sameLen) copy![i] = previous![i];
        continue;
      }
      let old = previous?.[i];
      if (old !== undefined && (raw === old || (raw !== null && typeof raw === 'object' && immutable?.get(raw) === old))) {
        if (!sameLen) copy![i] = old;
        continue;
      }
      if (identity && previous && raw && typeof raw === 'object') {
        const id = raw[identity];
        if ((typeof id === 'string' || typeof id === 'number') && id !== old?.[identity]) {
          byId ??= new Map(previous.map(item => [item?.[identity], item]));
          old = byId.get(id);
        }
      }
      // Identity only selects an earlier capture. Mutable inputs still need a value comparison.
      const item = capture(raw, old, immutable);
      if (sameLen) {
        if (!copy && item !== previous![i]) copy = previous!.slice();
        if (copy) copy[i] = item;
      } else {
        copy![i] = item;
      }
    }
    const out = copy ?? previous!;
    if (immutable && out.length >= 64) immutableArraySource.set(out, value);
    return out;
  }
  return captureRecord(value as Fields, base, immutable, (key, field, prev) => {
    // A registered collection owns immutable rows. Avoid reading its lazy
    // features array, even when switching back to an ordinary collection.
    if (key === 'data') {
      if (isIndexedCollection(field)) return field;
      if (isIndexedCollection(prev)) prev = undefined;
    }
    if (key === 'features' && prev === undefined && immutable && Array.isArray(field) && field.length >= 64) {
      return captureRows(field, immutable);
    }
    const childIdentity = key === 'layers' || key === 'features' ? 'id' : key === 'overlays' ? 'scope' : undefined;
    return captureField(field, prev, immutable, childIdentity);
  });
}

const editable = new Set(['paint', 'layout', 'filter', 'minzoom', 'maxzoom']);
const styleFields = new Set(['layers', 'sources', 'state']);
const dataField = new Set(['data']);

function sameExcept(a: Fields, b: Fields, except: Set<string>): boolean {
  return Object.keys(a).every(key => except.has(key) || a[key] === b[key])
    && Object.keys(b).every(key => except.has(key) || Object.hasOwn(a, key));
}

export type LayerMove = { type: 'move-layer'; id: string; before: string | null };
type FeatureDiff = { upsert: object[]; remove: string[] };

// Only explicitly registered, immutable FeatureCollections
// can bypass capture. Ordinary GeoJSON, including proxies, keeps its usual path.
export const indexedCollections = new WeakMap<object, FeatureSet>();

// Session captures contain only plain JSON. Serialize just the ancestors of
// received collections here, preserving key order and normal JSON escaping.
function withFields(record: object, fields: Map<string, string>): string {
  const parts: string[] = [];
  for (const [key, value] of Object.entries(record)) {
    const json = fields.get(key) ?? JSON.stringify(value);
    if (json !== undefined) parts.push(JSON.stringify(key) + ':' + json);
  }
  return '{' + parts.join(',') + '}';
}

export function stringifyCapturedStyle(style: StyleSpecification): string {
  const sources = new Map<string, string>();
  for (const [id, source] of Object.entries(style.sources ?? {})) {
    if (source?.type !== 'geojson' || typeof source.data !== 'object') continue;
    const set = indexedCollections.get(source.data);
    const json = set && receivedJson(set);
    if (json) sources.set(id, withFields(source, new Map([['data', json]])));
  }
  if (!sources.size) return JSON.stringify(style);
  return withFields(style, new Map([['sources', withFields(style.sources, sources)]]));
}

/** @internal Whether this is the `data` of a FeatureSet, which never changes. Compare it by reference:
 * reading its `features` builds the whole array. */
export function isIndexedCollection(data: unknown): boolean {
  return data !== null && typeof data === 'object' && indexedCollections.has(data);
}

export function sameValue(a: unknown, b: unknown): boolean {
  // Encoded worker declarations use NaN for an already acknowledged source.
  if (a === b || (Number.isNaN(a) && Number.isNaN(b))) return true;
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false;
  if (Array.isArray(a)) {
    if (!Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (!sameValue(a[i], b[i])) return false;
    return true;
  }
  if (Array.isArray(b)) return false;
  // Distinct collection values must not be expanded just to coalesce pending requests.
  if (isIndexedCollection(a) || isIndexedCollection(b)) return false;
  const oa = a as Record<string, unknown>, ob = b as Record<string, unknown>;
  let count = 0;
  for (const key in oa) {
    if (!Object.hasOwn(oa, key)) continue;
    count++;
    if (!Object.hasOwn(ob, key) || !sameValue(oa[key], ob[key])) return false;
  }
  for (const key in ob) {
    if (!Object.hasOwn(ob, key)) continue;
    if (--count < 0) return false;
  }
  return count === 0;
}

export function indexedDiff(before: object, after: object): FeatureDiff | undefined {
  const left = indexedCollections.get(before), right = indexedCollections.get(after);
  if (!left || !right) return;
  const change = diffFeatures(right, left);
  if (change.kind === 'patch') return { upsert: change.upsert, remove: change.remove };
}

// The wire patch is relative to the current core. Replay needs the complete capture.
export type SourceUpdate = { type: 'update-source-data'; id: string; data: object; diff?: FeatureDiff };
export type StateEdit = { type: 'set-state-default'; key: string; value: unknown }
  | { type: 'remove-state-declaration'; key: string };
type Layer = StyleSpecification['layers'][number];
type Source = StyleSpecification['sources'][string];
export type SourceAdd = { type: 'add-source'; id: string; source: Extract<Source, { type: 'geojson' | 'vector' | 'raster' | 'raster-dem' | 'image' }> };
type SourceChange = SourceAdd | { type: 'remove-source'; id: string } | SourceUpdate;
type LayerChange = LayerMove | { type: 'remove-layer'; id: string }
  | { type: 'add-layer'; id: string; layer: Layer; before: string | null };
export type StyleEdit = LayerEdit | LayerChange | SourceChange | StateEdit;

// Scoped keys are already escaped during composition. Only simple declaration
// records round-trip through the VM. Removal and a literal null are distinct.
function planDefaults(before: StyleSpecification['state'], after: StyleSpecification['state']): StateEdit[] | null {
  if (before === after) return [];
  const record = (v: unknown): v is Fields => !!v && typeof v === 'object' && !Array.isArray(v);
  if ((before !== undefined && !record(before)) || (after !== undefined && !record(after))) return null;
  const simple = (v: unknown) => record(v) && Object.hasOwn(v, 'default') && Object.keys(v).length === 1;
  const updates: StateEdit[] = [];
  for (const key of new Set([...Object.keys(before ?? {}), ...Object.keys(after ?? {})])) {
    const a = before && Object.hasOwn(before, key) ? before[key] : undefined;
    const b = after && Object.hasOwn(after, key) ? after[key] : undefined;
    if (a === b) continue;
    if ((a !== undefined && !simple(a)) || (b !== undefined && !simple(b))) return null;
    if (b === undefined) updates.push({ type: 'remove-state-declaration', key });
    else updates.push({ type: 'set-state-default', key, value: b.default });
  }
  return updates;
}

function canStage(source: Source): source is SourceAdd['source'] {
  return source?.type === 'vector' || source?.type === 'raster' || source?.type === 'raster-dem'
    || source?.type === 'image' || source?.type === 'geojson';
}

const featureField = new Set(['features']);
// Owned captured `features` arrays whose IDs have already been verified unique under
// a given `promoteId` (`null` for top-level `id`). Never mutated, so subsequent
// same-length in-place edits can skip allocating a full ID map.
const validFeatureIds = new WeakMap<readonly unknown[], string | null>();

function collectionFields(data: unknown): Fields | undefined {
  if (data && typeof data === 'object' && 'type' in data && data.type === 'FeatureCollection') return data as Fields;
}

function featureDiff(old: object, source: Extract<Source, { type: 'geojson' }>): FeatureDiff | undefined {
  if (source.cluster || source.generateId || source.filter !== undefined
    || (source.promoteId !== undefined && typeof source.promoteId !== 'string')) return;
  const before = collectionFields(old);
  const after = collectionFields(source.data);
  if (!before || !after) return;
  if (indexedCollections.has(before) || indexedCollections.has(after)) {
    // The index is by top-level ID. Mixed representations and other ID
    // policies need a complete replacement, just like a reordered collection.
    return source.promoteId === undefined ? indexedDiff(before, after) : undefined;
  }
  if (!sameExcept(before, after, featureField)) return;
  const a = before.features, b = after.features;
  if (!Array.isArray(a) || !Array.isArray(b)) return;

  // Dense updates cost more to convert row by row than rebuilding the index.
  // Keep small edits incremental even for tiny collections.
  const limit = Math.max(8, b.length / 4);
  if (Math.abs(a.length - b.length) > limit) return;

  // Match the Rust row table and feature state. Numeric 7 aliases string "7".
  const promote = source.promoteId;
  const promoteKey = promote ?? null;
  function key(feature: Fields): string | number | undefined {
    if (feature?.type !== 'Feature') return;
    const id = promote === undefined ? feature.id : (feature.properties as Fields | null)?.[promote];
    if (typeof id === 'number' && Number.isSafeInteger(id)) return id;
    if (typeof id === 'string') {
      const n = Number(id);
      return Number.isSafeInteger(n) && String(n) === id ? n : id;
    }
  }
  // Walk both arrays together. Surviving rows must keep their order and new rows must follow
  // them, since anything else would change painting and query order. So a row of `a` that does
  // not line up was removed, and what is left of `b` at the end of `a` was appended.
  const upsert: object[] = [];
  const remove: string[] = [];
  let i = 0;
  for (let pos = 0; pos < a.length; pos++) {
    if (i < b.length && a[pos] === b[i]) {
      i++;
      continue;
    }
    const id = key(a[pos]);
    if (id === undefined) return;
    if (i < b.length && key(b[i]) === id) {
      // A removal can shift features keyed by a promoted property.
      if (pos === i || capture(b[i], a[pos]) !== a[pos]) upsert.push(b[i]);
      i++;
    } else remove.push(String(id));
    if (upsert.length + remove.length > limit) return;
  }
  const added = new Set<string | number>();
  for (; i < b.length; i++) {
    const id = key(b[i]);
    if (id === undefined || added.has(id)) return;
    added.add(id);
    upsert.push(b[i]);
    if (upsert.length + remove.length > limit) return;
  }
  // The core needs unique IDs. An added ID that `a` already has is a reordered row.
  const seen = validFeatureIds.get(a) === promoteKey ? undefined : new Set<string | number>();
  if (seen || added.size) {
    for (const feature of a) {
      const id = key(feature);
      if (id === undefined || added.has(id) || seen?.has(id)) return;
      seen?.add(id);
    }
  }
  validFeatureIds.set(a, promoteKey);
  validFeatureIds.set(b, promoteKey);
  return { upsert, remove };
}

// A full GeoJSON edit constructs a JSON tree alongside the live index. For
// large indexed sources the style reader can stream point rows instead.
function largeCollection(source: Source): boolean {
  if (source.type !== 'geojson' || source.filter !== undefined || !source.data || typeof source.data !== 'object') return false;
  // 1024 minimal point features cover the inline reader's 64 KiB minimum.
  return (indexedCollections.get(source.data)?.size ?? 0) >= 1024;
}

function planSources(before: StyleSpecification['sources'], after: StyleSpecification['sources']): SourceChange[] | null {
  if (before === after) return [];
  if (!before || !after || Array.isArray(before) || Array.isArray(after)) return null;
  const updates: SourceChange[] = [];
  for (const [id, source] of Object.entries(before)) {
    if (Object.hasOwn(after, id)) continue;
    if (!id || !canStage(source)) return null;
    updates.push({ type: 'remove-source', id });
  }
  for (const [id, source] of Object.entries(after)) {
    if (!Object.hasOwn(before, id)) {
      if (!id || !canStage(source) || largeCollection(source)) return null;
      updates.push({ type: 'add-source', id, source });
      continue;
    }
    const old = before[id];
    if (source === old) continue;
    if (!id || source?.type !== 'geojson' || old?.type !== 'geojson'
      || !sameExcept(old, source, dataField) || !old.data || typeof old.data !== 'object'
      || !source.data || typeof source.data !== 'object' || Array.isArray(source.data)) return null;
    const diff = featureDiff(old.data, source);
    if (!diff && largeCollection(source)) return null;
    const update: SourceUpdate = { type: 'update-source-data', id, data: source.data };
    if (diff) update.diff = diff;
    updates.push(update);
  }
  return updates;
}

// Find a longest increasing subsequence of original positions. Keep those
// layers in place and move each remaining layer once, from top to bottom,
// so the anchor is already in its final relative position.
export function planMoves(old: readonly string[], next: readonly string[]): LayerMove[] | null {
  if (old.length !== next.length) return null;
  const positions = new Map(old.map((id, i) => [id, i]));
  if (positions.size !== old.length || new Set(next).size !== next.length) return null;
  const prior: number[] = [];
  const tails: number[] = [];
  const indices: number[] = [];
  for (const [i, id] of next.entries()) {
    const pos = positions.get(id);
    if (!id || typeof id !== 'string' || pos === undefined) return null;
    let lo = 0, hi = tails.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (tails[mid] < pos) lo = mid + 1;
      else hi = mid;
    }
    prior.push(lo ? indices[lo - 1] : -1);
    tails[lo] = pos;
    indices[lo] = i;
  }
  const moves: LayerMove[] = [];
  let keep = indices.at(-1);
  for (let i = next.length - 1; i >= 0; --i) {
    if (i === keep) keep = prior[i];
    else moves.push({ type: 'move-layer', id: next[i], before: next[i + 1] ?? null });
  }
  return moves;
}

// Resolve anchors among the survivors first. Insert from the top down so
// every anchor exists when the operation reaches the editor. Replay can
// include a remove/add pair for an original name with a new identity.
export function planStructure(old: readonly string[], next: readonly Layer[], replaced?: ReadonlySet<string>): LayerChange[] | null {
  const live = new Set(next.map(layer => layer.id));
  if (live.size !== next.length || new Set(old).size !== old.length
    || old.some(id => !id || typeof id !== 'string') || next.some(l => !l.id || typeof l.id !== 'string')) return null;
  const changes: LayerChange[] = [];
  const kept = new Set<string>();
  for (const id of old) {
    if (!live.has(id) || replaced?.has(id)) changes.push({ type: 'remove-layer', id });
    else kept.add(id);
  }
  const moves = planMoves([...kept], next.map(l => l.id).filter(id => kept.has(id)))!;
  for (const move of moves) changes.push(move);
  for (let i = next.length - 1; i >= 0; --i) {
    const layer = next[i];
    if (!kept.has(layer.id)) changes.push({ type: 'add-layer', id: layer.id, layer, before: next[i + 1]?.id ?? null });
  }
  return changes;
}

// null means replace the document. A batch must match fresh compilation,
// including when an edit removes one bound or an inherited property.
export function planEdits(before: StyleSpecification, after: StyleSpecification): StyleEdit[] | null {
  if (before === after) return [];
  if (!sameExcept(before, after, styleFields)) return null;
  const sources = planSources(before.sources, after.sources);
  const defaults = planDefaults(before.state, after.state);
  if (!sources || !defaults) return null;
  const edits: StyleEdit[] = [...sources, ...defaults];
  if (before.layers === after.layers) return edits;
  const rootEdits = edits.length;
  const reordered = before.layers.length !== after.layers.length || after.layers.some((layer, i) => layer.id !== before.layers[i].id);
  let prior: Map<string, StyleSpecification['layers'][number]> | undefined;
  if (reordered) {
    if (before.layers.some(layer => 'ref' in layer)) return null;
    const moves = planStructure(before.layers.map(l => l.id), after.layers);
    if (moves === null) return null;
    for (const move of moves) edits.push(move);
    prior = new Map(before.layers.map(layer => [layer.id, layer]));
  }
  for (const [i, layer] of after.layers.entries()) {
    const old = prior ? prior.get(layer.id) : before.layers[i];
    if (!old || old === layer) continue;
    if (!sameExcept(old, layer, editable)) return null;
    // An explicit null in a snapshot must go through document validation.
    // In the legacy edit API it can mean removal of a declaration.
    for (const field of editable) {
      if ((layer as Fields)[field] === null) return null;
    }
    const id = layer.id;
    for (const type of ['paint', 'layout'] as const) {
      if (old[type] === layer[type]) continue;
      const a = (old[type] ?? {}) as Fields;
      const b = (layer[type] ?? {}) as Fields;
      for (const property of new Set([...Object.keys(a), ...Object.keys(b)])) {
        if (a[property] === b[property]) continue;
        if (b[property] === null) return null;
        edits.push({ type, id, property, value: b[property] ?? null });
      }
    }
    const filter = 'filter' in layer ? layer.filter : undefined;
    if (filter !== ('filter' in old ? old.filter : undefined)) edits.push({ type: 'filter', id, filter: filter ?? null });
    if (old.minzoom !== layer.minzoom || old.maxzoom !== layer.maxzoom) {
      edits.push({ type: 'zoom-range', id, min: layer.minzoom ?? null, max: layer.maxzoom ?? null });
    }
  }
  // The editor freezes inherited values. Recompile so an unchanged child
  // sees a new declaration on its parent in a submitted style.
  return edits.length > rootEdits && after.layers.some(layer => 'ref' in layer) ? null : edits;
}
