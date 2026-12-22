import type { LayerEdit, StyleSpecification } from './api.ts';

type Fields = Record<string, unknown>;

// Read mutable JSON (including reactive proxies) now. Only compare against
// values we own. Reuse equal branches so the planner can skip entire layers.
export function capture(value: unknown, base?: unknown, immutable?: WeakMap<object, unknown>): unknown {
  if (typeof value === 'number' && !Number.isFinite(value)) throw new TypeError('Expected a finite JSON number');
  if (value === null || typeof value !== 'object') {
    if (typeof value === 'function' || typeof value === 'bigint' || typeof value === 'symbol') {
      throw new TypeError('Expected JSON data');
    }
    return value;
  }
  if (value === base || (base !== undefined && immutable?.get(value) === base)) return base;
  const owned = captureObject(value, base, immutable);
  immutable?.set(value, owned);
  return owned;
}

function captureObject(value: object, base: unknown, immutable?: WeakMap<object, unknown>): unknown {
  if (Array.isArray(value)) {
    const previous = Array.isArray(base) ? base : undefined;
    let copy: unknown[] | undefined = previous?.length === value.length ? undefined : [];
    for (let i = 0; i < value.length; i++) {
      const item = capture(value[i] ?? null, previous?.[i], immutable);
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
    const item = capture(field, previous?.[key], immutable);
    result[key] = item;
    count++;
    if (item !== previous?.[key]) same = false;
  }
  return same && Object.keys(previous!).length === count ? previous : result;
}

const editable = new Set(['paint', 'layout', 'filter', 'minzoom', 'maxzoom']);
const layers = new Set(['layers']);

function sameExcept(a: Fields, b: Fields, except: Set<string>): boolean {
  return Object.keys(a).every(key => except.has(key) || a[key] === b[key])
    && Object.keys(b).every(key => except.has(key) || Object.hasOwn(a, key));
}

// null means replace the document. A batch must match fresh compilation,
// including when an edit removes one bound or an inherited property.
export function planEdits(before: StyleSpecification, after: StyleSpecification): LayerEdit[] | null {
  if (before === after) return [];
  if (!sameExcept(before, after, layers) || before.layers.length !== after.layers.length) return null;
  const edits: LayerEdit[] = [];
  for (const [i, layer] of after.layers.entries()) {
    const old = before.layers[i];
    if (old === layer) continue;
    if (!sameExcept(old, layer, editable)) return null;
    const id = layer.id;
    for (const type of ['paint', 'layout'] as const) {
      if (old[type] === layer[type]) continue;
      const a = (old[type] ?? {}) as Fields;
      const b = (layer[type] ?? {}) as Fields;
      for (const property of new Set([...Object.keys(a), ...Object.keys(b)])) {
        if (a[property] === b[property]) continue;
        // An explicit null in a document is distinct from deleting a property.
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
  return edits.length && after.layers.some(layer => 'ref' in layer) ? null : edits;
}
