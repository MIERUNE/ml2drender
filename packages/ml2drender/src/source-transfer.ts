// Sends the sources of immutable snapshots to a worker. Both ends keep the last source sent under each
// scope and ID. Messages arrive in order, so the next one only has to say what differs from it, whether
// or not the worker accepted the declaration in between.

type Fields = Record<string, unknown>;

/** A source taken out of a snapshot. `overlay` is its index there, or -1 for the base style. */
export interface DetachedSource {
  readonly overlay: number;
  readonly scope: string | null;
  readonly id: string;
  readonly source: Fields;
}

interface Rows {
  /** Pairs of a position in the previous array, or -1 for `added`, and a number of rows. */
  readonly runs: number[];
  readonly added: unknown[];
}

export interface SentSource {
  readonly overlay: number;
  readonly scope: string | null;
  readonly id: string;
  /** Omitted if the source is the one sent before. With `rows`, its feature array is left out. */
  readonly source?: Fields;
  readonly rows?: Rows;
}

/** The sources last sent, by scope (`null` for the base style) and ID. */
export type KnownSources = Map<string | null, Map<string, Fields>>;

type Fragment = { scope?: string; style?: { sources?: unknown } };
type Snapshot = { style?: unknown; overlays?: unknown };

const isRecord = (value: unknown): value is Fields => !!value && typeof value === 'object' && !Array.isArray(value);

function* fragments(snapshot: Snapshot): Generator<[number, Fragment]> {
  if (isRecord(snapshot.style)) yield [-1, snapshot as Fragment];
  if (Array.isArray(snapshot.overlays)) {
    for (const [i, overlay] of snapshot.overlays.entries()) {
      if (isRecord(overlay) && typeof overlay.scope === 'string') yield [i, overlay as Fragment];
    }
  }
}

/** Replace each source of the snapshot with `null`, which keeps the order of the IDs. */
export function detachSources<T extends Snapshot>(snapshot: T): { snapshot: T; detached: DetachedSource[] } {
  const detached: DetachedSource[] = [];
  const strip = <F extends Fragment>(fragment: F, overlay: number): F => {
    const sources = fragment.style?.sources;
    if (!isRecord(sources)) return fragment;
    let rest: Fields | undefined;
    for (const [id, source] of Object.entries(sources)) {
      if (!isRecord(source)) continue;
      detached.push({ overlay, scope: overlay < 0 ? null : fragment.scope!, id, source });
      (rest ??= { ...sources })[id] = null;
    }
    return rest ? { ...fragment, style: { ...fragment.style, sources: rest } } : fragment;
  };
  let out = snapshot;
  for (const [i, fragment] of fragments(snapshot)) {
    const stripped = strip(fragment, i);
    if (stripped === fragment) continue;
    if (i < 0) out = { ...out, style: stripped.style };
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
    x.source === b[i].source && x.id === b[i].id && x.scope === b[i].scope && x.overlay === b[i].overlay);
}

function features(source: Fields): unknown[] | undefined {
  const data = source.type === 'geojson' ? source.data : undefined;
  return isRecord(data) && Array.isArray(data.features) ? data.features : undefined;
}

/** Describe `next` by the rows it shares with `previous`. Any two arrays give a correct result. */
function diffRows(previous: readonly unknown[], next: readonly unknown[]): Rows {
  const runs: number[] = [];
  const added: unknown[] = [];
  const push = (at: number) => {
    const last = runs.length - 2;
    if (last >= 0 && (at < 0 ? runs[last] < 0 : runs[last] >= 0 && runs[last] + runs[last + 1] === at)) runs[last + 1]++;
    else runs.push(at, 1);
  };
  let at = 0;
  let searches = 0;
  let positions: Map<unknown, number> | undefined;
  for (let i = 0; i < next.length; i++) {
    const row = next[i];
    if (at < previous.length && previous[at] === row) {
      push(at++);
      continue;
    }
    // Search unless the next rows line up, as when this one was replaced in place.
    // A few searches cost less than a table of all rows.
    let found = -1;
    if (previous.length && (i + 1 >= next.length || previous[at + 1] !== next[i + 1])) {
      if (searches++ < 4) found = previous.indexOf(row);
      else found = (positions ??= new Map(previous.map((r, j) => [r, j]))).get(row) ?? -1;
    }
    if (found >= 0) {
      push(found);
      at = found + 1;
    } else {
      push(-1);
      added.push(row);
      // Replaced, unless the next row shows that this one was inserted.
      if (i + 1 >= next.length || previous[at] !== next[i + 1]) at++;
    }
  }
  return { runs, added };
}

function joinRows(previous: readonly unknown[], { runs, added }: Rows): unknown[] {
  const out: unknown[] = [];
  let next = 0;
  for (let r = 0; r < runs.length; r += 2) {
    const from = runs[r] < 0 ? added : previous;
    let at = runs[r] < 0 ? next : runs[r];
    const end = at + runs[r + 1];
    if (runs[r] < 0) next = end;
    while (at < end) out.push(from[at++]);
  }
  return out;
}

const withFeatures = (source: Fields, rows: unknown[]): Fields =>
  ({ ...source, data: { ...source.data as Fields, features: rows } });

/** Drop what the snapshot no longer has. Both ends do this for each message, so they stay alike. */
function forget(known: KnownSources, snapshot: Snapshot, reuse: readonly string[] = []) {
  const live = new Map<string | null, Fields>();
  for (const [i, fragment] of fragments(snapshot)) {
    const sources = fragment.style?.sources;
    if (isRecord(sources)) live.set(i < 0 ? null : fragment.scope!, sources);
  }
  for (const [scope, sources] of known) {
    if (reuse.includes(scope === null ? 'style' : 'overlays')) continue;
    const left = live.get(scope);
    for (const id of sources.keys()) if (!left || !Object.hasOwn(left, id)) sources.delete(id);
    if (!sources.size) known.delete(scope);
  }
}

function remember(known: KnownSources, scope: string | null, id: string, source: Fields) {
  let sources = known.get(scope);
  if (!sources) known.set(scope, sources = new Map());
  sources.set(id, source);
}

/** Describe the sources against those sent before. Call `sent` once the message has been posted. */
export function encodeSources(
  known: KnownSources, snapshot: Snapshot, detached: readonly DetachedSource[], reuse?: readonly string[],
): { sources: SentSource[]; batches?: Map<number, unknown[]>; sent: () => void } {
  // Use the position in this submission, since even duplicate IDs must reach validation.
  let batches: Map<number, unknown[]> | undefined;
  function separate(index: number, rows: unknown[]) {
    if (rows.length < 16384 || typeof MessageChannel === 'undefined') return rows;
    (batches ??= new Map()).set(index, rows);
    return [];
  }
  // A scope can appear twice in a declaration that the worker will reject.
  const latest = new Map<string, Fields>();
  const sources = detached.map(({ overlay, scope, id, source }, index): SentSource => {
    const key = JSON.stringify([scope, id]);
    const previous = latest.get(key) ?? known.get(scope)?.get(id);
    latest.set(key, source);
    if (previous === source) return { overlay, scope, id };
    const before = previous && features(previous);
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
  for (const [index, { overlay, scope, id, source, rows }] of sources.entries()) {
    const batch = batches?.get(index);
    const previous = known.get(scope)?.get(id);
    let next = source ?? previous!;
    if (rows) next = withFeatures(next, joinRows(features(previous!)!, batch ? { ...rows, added: batch } : rows));
    else if (batch) next = withFeatures(next, batch);
    remember(known, scope, id, next);
    const fragment = overlay < 0 ? snapshot : (snapshot.overlays as unknown[])[overlay];
    ((fragment as Fragment).style!.sources as Fields)[id] = next;
  }
  forget(known, snapshot, reuse);
}
