// Sends the sources of immutable snapshots, and any FeatureSet, to a worker. Both ends keep the last
// source sent under each scope and ID. Messages arrive in order, so the next one only has to say what differs from it, whether
// or not the worker accepted the declaration in between.

import { receiveFeatures, transferFeatures, type FeatureSet, type FeatureTransfer } from './feature-set.ts';
import { diffRows, joinRows, type Rows } from './row-runs.ts';
import { indexedCollections, sameValue } from './snapshot.ts';

type Fields = Record<string, unknown>;
// Overlay names are strings. The base style and its projected overrides can
// share a source ID, but have independent transfer histories.
type SourceScope = string | null | false;
const PROJECTED = -2;
const scopeOf = (index: number, fragment: Fragment): SourceScope =>
  index === PROJECTED ? false : index < 0 ? null : fragment.scope!;
export type SourceBatches = Map<number, Iterable<unknown[]>>;

/** A source taken out of a snapshot. `overlay` is its index there, -1 for the base style or -2 for projected batches. */
export interface DetachedSource {
  readonly overlay: number;
  readonly scope: SourceScope;
  readonly id: string;
  readonly source: Fields;
}

export interface SentSource {
  readonly overlay: number;
  readonly scope: SourceScope;
  readonly id: string;
  /** Omitted if the source is the one sent before. With `rows`, its feature array is left out. */
  readonly source?: Fields;
  readonly rows?: Rows;
  /** The receiver reconstructs source.data from chunks, without a second ID index. */
  readonly indexed?: FeatureTransfer;
}

/** The sources last sent, by scope (`null` for the base style) and ID. */
export type KnownSources = Map<SourceScope, Map<string, Fields>>;

type Fragment = { scope?: string; style?: { sources?: unknown } };
type Snapshot = { style?: unknown; overlays?: unknown; projectedBatches?: unknown };

const isRecord = (value: unknown): value is Fields => !!value && typeof value === 'object' && !Array.isArray(value);

function* fragments(snapshot: Snapshot): Generator<[number, Fragment]> {
  if (isRecord(snapshot.style)) yield [-1, snapshot as Fragment];
  if (isRecord(snapshot.projectedBatches)) yield [PROJECTED, { style: { sources: snapshot.projectedBatches } }];
  if (Array.isArray(snapshot.overlays)) {
    for (const [i, overlay] of snapshot.overlays.entries()) {
      if (isRecord(overlay) && typeof overlay.scope === 'string') yield [i, overlay as Fragment];
    }
  }
}

/** Replace each source of the snapshot with `null`, which keeps the order of the IDs.
 * If the caller may edit the snapshot later, pass `copy`. Only the sources of a FeatureSet are
 * detached then, with a copy of their other fields. */
export function detachSources<T extends Snapshot>(snapshot: T, copy?: (fields: Fields) => Fields): { snapshot: T; detached: DetachedSource[] } {
  const detached: DetachedSource[] = [];
  const strip = <F extends Fragment>(fragment: F, overlay: number): F => {
    const sources = fragment.style?.sources;
    if (!isRecord(sources)) return fragment;
    let rest: Fields | undefined;
    for (const [id, value] of Object.entries(sources)) {
      if (!isRecord(value)) continue;
      let source = value;
      if (copy) {
        if (overlay !== PROJECTED && source.type !== 'geojson') continue;
        // Read each field once, as a getter can return something else next time.
        const owned: Fields = { ...source };
        if (!indexedSource(owned)) {
          (rest ??= { ...sources })[id] = owned;
          continue;
        }
        const { data, ...fields } = owned;
        source = { ...copy(fields), data };
      }
      detached.push({ overlay, scope: scopeOf(overlay, fragment), id, source });
      (rest ??= { ...sources })[id] = null;
    }
    return rest ? { ...fragment, style: { ...fragment.style, sources: rest } } : fragment;
  };
  let out = snapshot;
  for (const [i, fragment] of fragments(snapshot)) {
    const stripped = strip(fragment, i);
    if (stripped === fragment) continue;
    if (i === PROJECTED) out = { ...out, projectedBatches: stripped.style!.sources };
    else if (i < 0) out = { ...out, style: stripped.style };
    else {
      const overlays = out.overlays === snapshot.overlays ? (snapshot.overlays as unknown[]).slice() : out.overlays as unknown[];
      overlays[i] = stripped;
      out = { ...out, overlays };
    }
  }
  return { snapshot: out, detached };
}

export function sameSources(a: readonly DetachedSource[] = [], b: readonly DetachedSource[] = []): boolean {
  return a.length === b.length && a.every((x, i) =>
    (x.source === b[i].source || (!!indexedSource(x.source) && sameValue(x.source, b[i].source)))
    && x.id === b[i].id && x.scope === b[i].scope && x.overlay === b[i].overlay);
}

function indexedSource(source?: Fields): FeatureSet | undefined {
  if (source && isRecord(source.data)) return indexedCollections.get(source.data);
}

function features(source: Fields): unknown[] | undefined {
  const data = source.type === 'geojson' || 'projjson' in source ? source.data : undefined;
  return isRecord(data) && Array.isArray(data.features) ? data.features : undefined;
}

const withFeatures = (source: Fields, rows: unknown[]): Fields =>
  ({ ...source, data: { ...source.data as Fields, features: rows } });

/** Drop what the snapshot no longer has or holds itself. Both ends do this for each message, so they stay alike. */
function forget(known: KnownSources, snapshot: Snapshot, reuse: readonly string[] = []) {
  const live = new Map<SourceScope, Fields>();
  for (const [i, fragment] of fragments(snapshot)) {
    const sources = fragment.style?.sources;
    if (isRecord(sources)) live.set(scopeOf(i, fragment), sources);
  }
  for (const [scope, sources] of known) {
    if (scope !== false && reuse.includes(scope === null ? 'style' : 'overlays')) continue;
    const left = live.get(scope);
    for (const id of sources.keys()) if (!left || !Object.hasOwn(left, id) || isRecord(left[id])) sources.delete(id);
    if (!sources.size) known.delete(scope);
  }
}

function remember(known: KnownSources, scope: SourceScope, id: string, source: Fields) {
  let sources = known.get(scope);
  if (!sources) known.set(scope, sources = new Map());
  sources.set(id, source);
}

/** Describe the sources against those sent before. Call `sent` once the message has been posted. */
export function encodeSources(
  known: KnownSources, snapshot: Snapshot, detached: readonly DetachedSource[], reuse?: readonly string[],
): { sources: SentSource[]; batches?: SourceBatches; sent: () => void } {
  // Use the position in this submission, since even duplicate IDs must reach validation.
  let batches: SourceBatches | undefined;
  function batch(index: number, parts: Iterable<unknown[]>) {
    (batches ??= new Map()).set(index, parts);
  }
  function* slices(rows: unknown[]) {
    for (let i = 0; i < rows.length; i += 1024) yield rows.slice(i, i + 1024);
  }
  function separate(index: number, rows: unknown[]) {
    if (rows.length < 16384 || typeof MessageChannel === 'undefined') return rows;
    batch(index, slices(rows));
    return [];
  }
  // A scope can appear twice in a declaration that the worker will reject.
  const latest = new Map<string, Fields>();
  const sources = detached.map(({ overlay, scope, id, source }, index): SentSource => {
    const key = JSON.stringify([scope, id]);
    const previous = latest.get(key) ?? known.get(scope)?.get(id);
    latest.set(key, source);
    if (previous === source) return { overlay, scope, id };
    const current = indexedSource(source);
    const prior = indexedSource(previous);
    if (current) {
      const { data, ...settings } = source;
      const send = current.size >= 16384 && typeof MessageChannel !== 'undefined'
        ? (parts: Iterable<unknown[]>) => batch(index, parts) : undefined;
      return { overlay, scope, id, source: settings, indexed: transferFeatures(current, prior, send) };
    }
    // A FeatureSet's features getter materializes the entire old collection.
    const before = !prior && previous ? features(previous) : undefined;
    const after = features(source);
    if (!after) return { overlay, scope, id, source };
    if (!before) {
      const rows = separate(index, after);
      return { overlay, scope, id, source: rows === after ? source : withFeatures(source, rows) };
    }
    const { runs, added } = diffRows(before, after);
    return { overlay, scope, id, source: withFeatures(source, []), rows: { runs, added: separate(index, added) } };
  });
  return {
    sources, batches,
    sent() {
      for (const { scope, id, source } of detached) remember(known, scope, id, source);
      forget(known, snapshot, reuse);
    },
  };
}

/** Put the sources back into a received snapshot, which this changes. */
export function attachSources(
  known: KnownSources, snapshot: Snapshot, sources: readonly SentSource[], reuse?: readonly string[],
  batches?: ReadonlyMap<number, unknown[]>,
): void {
  const restored = sources.map(({ overlay, scope, id, source, rows, indexed }, index) => {
    const batch = batches?.get(index);
    const previous = known.get(scope)?.get(id);
    let next = source ?? previous!;
    if (indexed) {
      const wire = !batch ? indexed : indexed.kind === 'replace'
        ? { ...indexed, chunks: batch as typeof indexed.chunks }
        : { ...indexed, edits: batch as typeof indexed.edits };
      next = { ...next, data: receiveFeatures(wire, indexedSource(previous)) };
    } else if (rows) next = withFeatures(next, joinRows(features(previous!)!, batch ? { ...rows, added: batch } : rows));
    else if (batch) next = withFeatures(next, batch);
    remember(known, scope, id, next);
    return { overlay, id, next };
  });
  // As on the sending side, while `null` still marks the detached sources.
  forget(known, snapshot, reuse);
  for (const { overlay, id, next } of restored) {
    if (overlay === PROJECTED) {
      (snapshot.projectedBatches as Fields)[id] = next;
      continue;
    }
    const fragment = overlay < 0 ? snapshot : (snapshot.overlays as unknown[])[overlay];
    ((fragment as Fragment).style!.sources as Fields)[id] = next;
  }
}
