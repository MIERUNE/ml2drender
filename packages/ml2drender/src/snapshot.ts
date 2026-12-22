import type { LayerEdit, StyleSpecification } from './api.ts';

type Fields = Record<string, unknown>;

// Read mutable JSON (including reactive proxies) now. Only compare against
// values we own. Reuse equal branches so the planner can skip entire layers.
export function capture(value: unknown, base?: unknown, immutable?: WeakMap<object, unknown>): unknown {
  return captureField(value, base, immutable);
}

function captureField(value: unknown, base: unknown, immutable?: WeakMap<object, unknown>, identity?: 'id' | 'scope'): unknown {
  if (typeof value === 'number' && !Number.isFinite(value)) throw new TypeError('Expected a finite JSON number');
  if (value === null || typeof value !== 'object') {
    if (typeof value === 'function' || typeof value === 'bigint' || typeof value === 'symbol') {
      throw new TypeError('Expected JSON data');
    }
    return value;
  }
  if (value === base || (base !== undefined && immutable?.get(value) === base)) return base;
  const owned = captureObject(value, base, immutable, identity);
  immutable?.set(value, owned);
  return owned;
}

function captureObject(value: object, base: unknown, immutable?: WeakMap<object, unknown>, identity?: 'id' | 'scope'): unknown {
  if (Array.isArray(value)) {
    const previous = Array.isArray(base) ? base : undefined;
    let byId: Map<string, unknown> | undefined;
    let copy: unknown[] | undefined = previous?.length === value.length ? undefined : [];
    for (let i = 0; i < value.length; i++) {
      const raw = value[i] ?? null;
      let old = previous?.[i];
      if (identity && previous && raw && typeof raw === 'object') {
        const id = raw[identity];
        if (typeof id === 'string' && id !== old?.[identity]) {
          byId ??= new Map(previous.map(item => [item?.[identity], item]));
          old = byId.get(id);
        }
      }
      // Identity only selects an earlier capture. Mutable inputs still need a value comparison.
      const item = capture(raw, old, immutable);
      if (!copy && item !== previous![i]) copy = previous!.slice(0, i);
      copy?.push(item);
    }
    return copy ?? previous;
  }
  const previous = base && typeof base === 'object' && !Array.isArray(base) ? base as Fields : undefined;
  const keys = Object.keys(value);
  const result: Fields = Object.create(null);
  let same = previous !== undefined;
  let count = 0;
  for (const key of keys) {
    const field = (value as Fields)[key];
    if (field === undefined) continue;
    const identity = key === 'layers' ? 'id' : key === 'overlays' ? 'scope' : undefined;
    const item = captureField(field, previous?.[key], immutable, identity);
    result[key] = item;
    count++;
    if (item !== previous?.[key]) same = false;
  }
  return same && Object.keys(previous!).length === count ? previous : result;
}

const editable = new Set(['paint', 'layout', 'filter', 'minzoom', 'maxzoom']);
const styleFields = new Set(['layers', 'sources', 'state']);
const dataField = new Set(['data']);

function sameExcept(a: Fields, b: Fields, except: Set<string>): boolean {
  return Object.keys(a).every(key => except.has(key) || a[key] === b[key])
    && Object.keys(b).every(key => except.has(key) || Object.hasOwn(a, key));
}

export type LayerMove = { type: 'move-layer'; id: string; before: string | null };
export type SourceUpdate = { type: 'update-source-data'; id: string; data: object };
export type StateEdit = { type: 'set-state-default'; key: string; value: unknown }
  | { type: 'remove-state-declaration'; key: string };
export type StyleEdit = LayerEdit | LayerMove | SourceUpdate | StateEdit;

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

// Only captured inline payloads can be swapped on a live source. Changing
// a URL or a tiling, filtering or ID option needs the full source lifecycle.
function planSources(before: StyleSpecification['sources'], after: StyleSpecification['sources']): SourceUpdate[] | null {
  if (before === after) return [];
  if (!before || !after || Object.keys(before).length !== Object.keys(after).length) return null;
  const updates: SourceUpdate[] = [];
  for (const [id, source] of Object.entries(after)) {
    if (!Object.hasOwn(before, id)) return null;
    const old = before[id];
    if (source === old) continue;
    if (!id || source?.type !== 'geojson' || old?.type !== 'geojson'
      || !sameExcept(old, source, dataField) || !old.data || typeof old.data !== 'object'
      || typeof source.data === 'string') return null;
    if (!source.data || typeof source.data !== 'object' || Array.isArray(source.data)) {
      throw new TypeError(`Expected GeoJSON data for source "${id}"`);
    }
    updates.push({ type: 'update-source-data', id, data: source.data });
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

// null means replace the document. A batch must match fresh compilation,
// including when an edit removes one bound or an inherited property.
export function planEdits(before: StyleSpecification, after: StyleSpecification): StyleEdit[] | null {
  if (before === after) return [];
  if (!sameExcept(before, after, styleFields) || before.layers.length !== after.layers.length) return null;
  const sources = planSources(before.sources, after.sources);
  const defaults = planDefaults(before.state, after.state);
  if (!sources || !defaults) return null;
  const edits: StyleEdit[] = [...sources, ...defaults];
  if (before.layers === after.layers) return edits;
  const rootEdits = edits.length;
  const reordered = after.layers.some((layer, i) => layer.id !== before.layers[i].id);
  let prior: Map<string, StyleSpecification['layers'][number]> | undefined;
  if (reordered) {
    const moves = planMoves(before.layers.map(l => l.id), after.layers.map(l => l.id));
    if (moves === null) return null;
    for (const move of moves) edits.push(move);
    prior = new Map(before.layers.map(layer => [layer.id, layer]));
  }
  for (const [i, layer] of after.layers.entries()) {
    const old = prior ? prior.get(layer.id)! : before.layers[i];
    if (old === layer) continue;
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
