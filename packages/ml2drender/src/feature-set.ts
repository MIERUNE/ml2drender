import { diffRows, joinRows, type Rows } from './row-runs.ts';
import { capture, indexedCollections, sameValue } from './snapshot.ts';
import type { StyleSpecification } from './api.ts';
import { moveVertices, vertexMoves, type VertexMove } from './vertex-moves.ts';

type Id = number | string;
type Source = Extract<StyleSpecification['sources'][string], { type: 'geojson' }>;
type Collection = Extract<Source['data'], { type: 'FeatureCollection' }>;
type Input = Collection['features'][number];
type IndexedFeature = Input & { id: Id };
type FeatureSetPatch = { kind: 'patch'; upsert: IndexedFeature[]; remove: string[] };
type Change = FeatureSetPatch | { kind: 'replace' };
type Chunk = { key: symbol; rows: IndexedFeature[]; json?: string };
// Rows whose vertices moved keep their positions in the block.
type ChunkEdit = { at: number } & ({ rows: Rows<IndexedFeature>; moves?: undefined } | { rows?: undefined; moves: [row: number, moves: VertexMove[]][] });
export type FeatureTransfer =
  | { kind: 'replace'; chunks: string[]; size: number }
  | { kind: 'patch'; edits: ChunkEdit[]; layout?: number[]; size: number };

// A Worker only needs rows to serialize a full snapshot or compare changed
// chunks. Keep untouched blocks as JSON without retaining the parsed graph.
function packedChunk(json: string): Chunk {
  // Before reusing an untrusted message as a JSON fragment, require one
  // complete, nonempty array. Discard the temporary rows one block at a time.
  if (typeof json !== 'string' || json[0] !== '[' || json.at(-1) !== ']' || !JSON.parse(json).length) {
    throw new TypeError('Expected a nonempty feature block');
  }
  // Applying an edit and diffing it against the applied snapshot must see
  // the same row objects. Cache only the blocks opened for edits.
  let rows: IndexedFeature[] | undefined;
  return { key: Symbol(), json, get rows() { return rows ??= JSON.parse(json) as IndexedFeature[]; } };
}

type Shard = Map<Id, symbol>;
type Index = (Shard | undefined)[];
type Fields = Readonly<Record<string, unknown>>;
type Key = string | readonly string[];
// Shared by every value derived from one collection.
type Lineage = { next: number; negativeNext?: number; readonly key?: Key };
const MAX_ROWS = 256;
const TARGET_ROWS = MAX_ROWS * 3 / 4;
const SHARD_BITS = 13;
const SHARDS = 1 << SHARD_BITS;
// Svelte's `$state` proxies objects whose prototype is Object.prototype, even frozen
// ones, which hides their identity. One more level keeps the data as it is.
const dataPrototype = Object.freeze(Object.create(Object.prototype));

// Rust and featureState alias 7 and "7", but not "07".
function key(id: Id | undefined): Id {
  if (typeof id === 'string') {
    const n = Number(id);
    return Number.isSafeInteger(n) && String(n) === id ? n : id;
  }
  if (typeof id !== 'number' || !Number.isSafeInteger(id)) throw new TypeError('Invalid feature ID');
  return id;
}

function keyValue(fields: Fields | null | undefined, name: string): Id {
  const value = fields && Object.hasOwn(fields, name) ? fields[name] : undefined;
  if (typeof value !== 'string' && !Number.isSafeInteger(value)) {
    throw new TypeError(`Expected a string or safe integer in key property ${JSON.stringify(name)}`);
  }
  return value as Id;
}

// Encode a list as JSON so that ("1", "23") and ("12", "3") stay distinct. Its parts
// follow the ID rules: 7 and "7" are equal, "07" is another value.
function makeId(name: Key, fields: Fields | null | undefined): Id {
  return typeof name === 'string' ? keyValue(fields, name)
    : JSON.stringify(name.map(part => String(key(keyValue(fields, part)))));
}

function shard(id: Id): number {
  // Keep numeric IDs numeric. Mix the high bits too for IDs spaced 2^32 apart.
  if (typeof id === 'number') return Math.imul(id ^ Math.trunc(id / 2 ** 32), 0x9e3779b1) >>> (32 - SHARD_BITS);
  let h = 0;
  for (let i = 0; i < id.length; ++i) h = Math.imul(h ^ id.charCodeAt(i), 16777619);
  return h & (SHARDS - 1);
}

// A split can move several IDs in the same shard. Copy it just once.
function revise(index: Index, edit: (write: (id: Id) => Shard) => void): Index {
  const next = index.slice();
  edit(id => {
    const i = shard(id);
    if (next[i] === index[i]) next[i] = new Map(index[i]);
    return next[i]!;
  });
  return next;
}

function freeze(value: unknown): void {
  if (value && typeof value === 'object' && !Object.isFrozen(value)) {
    for (const child of Object.values(value)) freeze(child);
    Object.freeze(value);
  }
}

// Derive the ID from the captured properties. Reactive getters can change
// between reads, even within one synchronous operation.
function own(input: Input, name?: Key, base?: IndexedFeature): IndexedFeature {
  const row = capture(input, base) as IndexedFeature;
  if (row === base) return row;
  if (row.type !== 'Feature') throw new TypeError('Expected a feature');
  if (name !== undefined) {
    row.id = makeId(name, row.properties);
  }
  freeze(row);
  return row;
}

function reserve(counter: Lineage, id: Id) {
  // An explicit negative ID must not rewind the shared automatic sequence.
  if (typeof id !== 'number' || id < counter.next || counter.negativeNext !== undefined) return;
  if (id === Number.MAX_SAFE_INTEGER) counter.negativeNext = Number.MIN_SAFE_INTEGER;
  else counter.next = id + 1;
}

function diffChunk(previous: IndexedFeature[], next: IndexedFeature[]): Pick<ChunkEdit, 'rows' | 'moves'> {
  const moves: [number, VertexMove[]][] = [];
  let only = previous.length === next.length;
  for (let i = 0; only && i < next.length; ++i) {
    if (next[i] === previous[i]) continue;
    const moved = vertexMoves(previous[i], next[i]);
    if (moved) moves.push([i, moved]);
    else only = false;
  }
  return only ? { moves } : { rows: diffRows(previous, next) };
}

// Keep the wire format and renderer edits out of the public class.
/** Also collects the earlier version of each replaced feature in `replaced`. */
export let diffFeatures: (next: FeatureSet, before: FeatureSet, replaced?: Map<IndexedFeature, IndexedFeature>) => Change;
type BatchSink = (batches: Iterable<unknown[]>) => void;
export let transferFeatures: (next: FeatureSet, before?: FeatureSet, send?: BatchSink) => FeatureTransfer;
export let receiveFeatures: (wire: FeatureTransfer, before?: FeatureSet) => Collection;
export let receivedJson: (set: FeatureSet) => string | undefined;

/**
 * An immutable, ordered GeoJSON collection for editing by stable ID.
 * Pass {@link data} directly to a GeoJSON source. Each edit returns a new
 * value so a session can compare any two submissions, including undo.
 * @experimental
 */
export class FeatureSet {
  static {
    diffFeatures = (next, before, replaced) => next.#diff(before, replaced);
    transferFeatures = (next, before, send) => next.#transfer(before, send);
    receiveFeatures = FeatureSet.#receive;
    receivedJson = set => set.#receivedJson();
  }

  readonly #chunks: Chunk[];
  readonly #positions: Map<symbol, number>;
  readonly #editableIndex?: Index;
  readonly #counter: Lineage;
  #data?: Collection;
  /** Number of features, without reading the collection. */
  readonly size: number;

  get #index(): Index {
    if (!this.#editableIndex) throw new Error('Received collections are read-only');
    return this.#editableIndex;
  }

  private constructor(chunks: Chunk[], index: Index | undefined, counter: Lineage, size: number, positions?: Map<symbol, number>) {
    this.#chunks = chunks;
    this.#positions = positions ?? new Map(chunks.map((c, i) => [c.key, i]));
    this.#editableIndex = index;
    this.#counter = counter;
    this.size = size;
    Object.freeze(this);
  }

  /**
   * Copy features in drawing order. Each must have a unique string or safe integer ID.
   * With `key`, one property or an ordered list of properties supplies the ID
   * instead. Numeric 7 and string "7" identify the same feature, "07" is distinct.
   */
  static from(input: Iterable<Input>, options?: { key: string | readonly string[] }): FeatureSet {
    const option = options?.key;
    const name = Array.isArray(option) ? Object.freeze([...option]) : option;
    if (name !== undefined && typeof name !== 'string'
        && (!Array.isArray(name) || !name.length || name.some(part => typeof part !== 'string'))) {
      throw new TypeError('Expected at least one key property name');
    }
    const chunks: Chunk[] = [];
    const index: Index = new Array(SHARDS);
    const counter: Lineage = { next: 0, key: name };
    let size = 0;
    for (const feature of input) {
      const row = own(feature, name);
      const id = key(row.id);
      const table = index[shard(id)] ??= new Map();
      if (table.has(id)) throw new Error('Duplicate ID ' + id);
      reserve(counter, id);
      let chunk = chunks.at(-1);
      if (!chunk || chunk.rows.length === TARGET_ROWS) {
        chunk = { key: Symbol(), rows: [] };
        chunks.push(chunk);
      }
      chunk.rows.push(row);
      table.set(id, chunk.key);
      ++size;
    }
    return new FeatureSet(chunks, index, counter, size);
  }

  // A received collection already has the wire JSON for untouched blocks.
  // Only changed blocks need serialization when rebuilding the entire style.
  #receivedJson(): string | undefined {
    if (this.#editableIndex) return;
    const blocks = this.#chunks.map(c => (c.json ?? JSON.stringify(c.rows)).slice(1, -1));
    return `{"type":"FeatureCollection","features":[${blocks.join(',')}]}`;
  }

  /** Iterate over frozen features in drawing order. */
  *features(): IterableIterator<Readonly<IndexedFeature>> {
    // Full serialization must not populate the per-block edit cache.
    for (const chunk of this.#chunks) yield* chunk.json ? JSON.parse(chunk.json) : chunk.rows;
  }

  /**
   * GeoJSON for a source. Pass this object directly to preserve the index.
   * Reading its `features` property materializes a fresh array of frozen rows.
   */
  get data(): Collection {
    if (this.#data) return this.#data;
    const set = this;
    const data: Collection = {
      type: 'FeatureCollection',
      get features() { return Array.from(set.features()); },
    };
    Object.freeze(Object.setPrototypeOf(data, dataPrototype));
    indexedCollections.set(data, this);
    return this.#data = data;
  }

  #find(id: Id): [number, number] | undefined {
    const tag = this.#index[shard(id)]?.get(id);
    if (tag === undefined) return;
    const i = this.#positions.get(tag)!;
    return [i, this.#chunks[i].rows.findIndex(row => key(row.id) === id)];
  }

  #locate(id: Id): [number, number] {
    const position = this.#find(id);
    if (!position) throw new Error('Unknown ID ' + id);
    return position;
  }

  /** Read a frozen feature by its displayed ID. A missing selection returns undefined. */
  get(id: number | string): Readonly<IndexedFeature> | undefined {
    const position = this.#find(key(id));
    return position && this.#chunks[position[0]].rows[position[1]];
  }

  /** The ID of the feature with these key properties, whether or not it is present. */
  idOf(fields: Readonly<Record<string, unknown>>): number | string {
    if (this.#counter.key === undefined) throw new Error('This collection has no key');
    return makeId(this.#counter.key, fields);
  }

  #prepareUpdate(feature: Input, target?: Id): Input {
    const name = this.#counter.key;
    // Resolve a key only once. The one-argument form treats a supplied ID as
    // the original target, even if that row has since been removed.
    const input = { ...feature };
    if (name !== undefined) {
      // Read getters once, before locating the base for the deep capture. The
      // key fields are scalar, so a shallow copy of the properties suffices.
      if (input.properties) input.properties = { ...input.properties };
      const derived = makeId(name, input.properties);
      if (target !== undefined && key(derived) !== target) throw new Error('Feature key changed');
      if (target === undefined && input.id !== undefined && key(input.id) !== key(derived)) {
        throw new Error(`The key of ${input.id} changed to ${derived}. Remove the feature and insert it again`);
      }
      input.id = derived;
    }
    return input;
  }

  /** With a property key, an existing ID must still agree with the key. */
  update(feature: Input): FeatureSet;
  /** Check the derived key against a known target, even if the source has its own IDs. */
  update(id: number | string, feature: Input): FeatureSet;
  update(first: Id | Input, replacement?: Input): FeatureSet {
    const target = typeof first === 'object' ? undefined : key(first);
    const feature = typeof first === 'object' ? first : replacement;
    if (!feature) throw new TypeError('Expected a feature');
    const input = this.#prepareUpdate(feature, target);
    const id = target ?? key(input.id);
    const [i, j] = this.#locate(id);
    const { key: tag, rows } = this.#chunks[i];
    const previous = rows[j];
    // Preserve the stored ID when the caller supplies only a lookup alias.
    if (input.id === undefined) input.id = previous.id;
    const row = own(input, undefined, previous);
    if (row === previous) return this;
    if (key(row.id) !== id) throw new Error('Feature ID changed');
    const chunks = this.#chunks.slice();
    const updated = rows.slice();
    updated[j] = row;
    chunks[i] = { key: tag, rows: updated };
    return new FeatureSet(chunks, this.#index, this.#counter, this.size, this.#positions);
  }

  /**
   * Apply one batch of full features and removals. Existing IDs keep their
   * positions. New IDs append in input order. Each ID may occur only once
   * across both iterables. Removing an unknown ID throws.
   */
  patch({ upsert = [], remove = [] }: { upsert?: Iterable<Input>; remove?: Iterable<Id> }): FeatureSet {
    // Locate every edit in the original layout. No intermediate snapshots or
    // changes to the shared ID allocator if validation or an iterator fails.
    if (typeof remove === 'string') throw new TypeError('Expected a collection of IDs to remove');
    const seen = new Set<Id>();
    const claim = (id: Id) => {
      if (seen.has(id)) throw new Error('Duplicate ID ' + id);
      seen.add(id);
    };
    const changed = new Map<number, Map<number, IndexedFeature | null>>();
    const edit = (i: number, j: number, row: IndexedFeature | null) => {
      let rows = changed.get(i);
      if (!rows) changed.set(i, rows = new Map());
      rows.set(j, row);
    };
    const added: IndexedFeature[] = [];
    for (const feature of upsert) {
      const input = this.#prepareUpdate(feature);
      const id = key(input.id);
      claim(id);
      const at = this.#find(id);
      if (!at) {
        added.push(own(input));
        continue;
      }
      const [i, j] = at;
      const previous = this.#chunks[i].rows[j];
      const row = own(input, undefined, previous);
      if (row !== previous) edit(i, j, row);
    }
    const removed: Id[] = [];
    for (const value of remove) {
      const id = key(value);
      claim(id);
      const [i, j] = this.#locate(id);
      edit(i, j, null);
      removed.push(id);
    }
    if (!changed.size && !added.length) return this;

    // Only an empty block changes the positions of later blocks. No rows
    // move between surviving blocks, so their index entries stay valid.
    let chunks = this.#chunks.slice();
    let empty = false;
    for (const [i, edits] of changed) {
      const old = chunks[i];
      const rows = old.rows.slice();
      // Apply replacements before compacting deleted slots. Most blocks
      // have only one replacement and need no scan.
      let compact = false;
      for (const [j, row] of edits) {
        if (row === null) compact = true;
        else rows[j] = row;
      }
      if (compact) {
        let end = 0;
        for (let j = 0; j < rows.length; ++j) {
          if (edits.get(j) !== null) rows[end++] = rows[j];
        }
        rows.length = end;
      }
      chunks[i] = { key: old.key, rows };
      if (!rows.length) empty = true;
    }
    if (empty) chunks = chunks.filter(chunk => chunk.rows.length);
    let index = this.#index;
    if (added.length || removed.length) {
      index = revise(index, write => {
        for (const id of removed) write(id).delete(id);
        let tail = chunks.at(-1);
        const originalTail = tail && this.#chunks[this.#positions.get(tail.key)!];
        for (const row of added) {
          if (!tail || tail.rows.length >= TARGET_ROWS) {
            tail = { key: Symbol(), rows: [] };
            chunks.push(tail);
          } else if (tail === originalTail) {
            tail = { key: tail.key, rows: tail.rows.slice() };
            chunks[chunks.length - 1] = tail;
          }
          tail.rows.push(row);
          const id = key(row.id);
          write(id).set(id, tail.key);
          reserve(this.#counter, id);
        }
      });
    }
    const positions = !empty && chunks.length === this.#chunks.length ? this.#positions : undefined;
    return new FeatureSet(chunks, index, this.#counter, this.size + added.length - removed.length, positions);
  }

  /**
   * Append a feature or insert it before an existing ID. Without a property key,
   * omitting the ID allocates a number shared by no other automatic insertion
   * descended from this set, even after undo.
   */
  insert(input: Input, before?: number | string): FeatureSet {
    const [i, j] = before === undefined
      ? [Math.max(0, this.#chunks.length - 1), this.#chunks.at(-1)?.rows.length ?? 0]
      : this.#locate(key(before));
    const { key: name, next, negativeNext } = this.#counter;
    let automatic = false;
    if (name === undefined) {
      input = { ...input };
      if (input.id === undefined) {
        automatic = true;
        let candidate = negativeNext ?? next;
        if (negativeNext !== undefined) {
          while (candidate < 0 && this.#index[shard(candidate)]?.has(candidate)) ++candidate;
          if (candidate >= 0) throw new RangeError('Automatic feature IDs exhausted');
        }
        input.id = candidate;
      }
    }
    const row = own(input, name);
    const id = key(row.id);
    if (this.#index[shard(id)]?.has(id)) throw new Error('Duplicate ID ' + id);
    if (automatic && negativeNext !== undefined && typeof id === 'number') this.#counter.negativeNext = id + 1;
    else reserve(this.#counter, id);
    const chunks = this.#chunks.slice();
    const tag = chunks[i]?.key ?? Symbol();
    const rows = chunks[i]?.rows.slice() ?? [];
    rows.splice(j, 0, row);
    chunks[i] = { key: tag, rows };
    const index = revise(this.#index, write => {
      write(id).set(id, tag);
      if (rows.length <= MAX_ROWS) return;
      const right = { key: Symbol(), rows: rows.splice(MAX_ROWS / 2) };
      chunks.splice(i + 1, 0, right);
      for (const moved of right.rows) {
        const k = key(moved.id);
        write(k).set(k, right.key);
      }
    });
    const positions = chunks.length === this.#chunks.length ? this.#positions : undefined;
    return new FeatureSet(chunks, index, this.#counter, this.size + 1, positions);
  }

  /** Remove the feature with this ID. Throws if it is absent. */
  remove(id: number | string): FeatureSet {
    const k = key(id);
    const [i, j] = this.#locate(k);
    const { key: tag, rows } = this.#chunks[i];
    const index = revise(this.#index, write => write(k).delete(k));
    const chunks = this.#chunks.slice();
    if (rows.length === 1) {
      chunks.splice(i, 1);
      return new FeatureSet(chunks, index, this.#counter, this.size - 1);
    }
    const updated = rows.slice();
    updated.splice(j, 1);
    chunks[i] = { key: tag, rows: updated };
    return new FeatureSet(chunks, index, this.#counter, this.size - 1, this.#positions);
  }

  // Both ends track the last successfully posted value, independently of
  // style validation. Send positions within chunks, so only the editor needs
  // an ID index. A split or deletion can also change the chunk directory.
  // Serialize at most four blocks (1024 features) per message task.
  *#blocks(): Generator<string[]> {
    for (let i = 0; i < this.#chunks.length; i += 4) {
      yield this.#chunks.slice(i, i + 4).map(chunk => chunk.json ?? JSON.stringify(chunk.rows));
    }
  }

  #transfer(before?: FeatureSet, send?: BatchSink): FeatureTransfer {
    const layout = !before || this.#positions === before.#positions ? undefined
      : this.#chunks.map(chunk => before.#positions.get(chunk.key) ?? -1);
    if (!before || layout?.every(i => i < 0)) {
      if (send) send(this.#blocks());
      const chunks = send ? [] : this.#chunks.map(chunk => chunk.json ?? JSON.stringify(chunk.rows));
      return { kind: 'replace', chunks, size: this.size };
    }
    const edits: ChunkEdit[] = [];
    for (let i = 0; i < this.#chunks.length; ++i) {
      const old = before.#chunks[layout?.[i] ?? i];
      const chunk = this.#chunks[i];
      if (old !== chunk) edits.push({ at: i, ...diffChunk(old?.rows ?? [], chunk.rows) } as ChunkEdit);
    }
    if (send && edits.reduce((sum, e) => sum + (e.rows?.added ?? e.moves!).length, 0) >= 16384) {
      send((function* () {
        for (let i = 0; i < edits.length; i += 4) yield edits.slice(i, i + 4);
      })());
      return { kind: 'patch', edits: [], layout, size: this.size };
    }
    return { kind: 'patch', edits, layout, size: this.size };
  }

  static #receive(wire: FeatureTransfer, before?: FeatureSet): Collection {
    let chunks: Chunk[];
    let positions: Map<symbol, number> | undefined;
    if (wire.kind === 'replace') {
      chunks = wire.chunks.map(packedChunk);
    } else {
      if (!before) throw new Error('Missing previous collection');
      if (wire.edits.length === 0 && !wire.layout) return before.data;
      chunks = wire.layout ? wire.layout.map(i => before.#chunks[i]) : before.#chunks.slice();
      if (!wire.layout) positions = before.#positions;
      for (const { at, rows, moves } of wire.edits) {
        const old = chunks[at];
        let next: IndexedFeature[];
        if (rows) next = joinRows(old?.rows ?? [], rows);
        else {
          next = old.rows.slice();
          for (const [row, moved] of moves) {
            // Rows from a packed block are not frozen yet.
            freeze(next[row]);
            next[row] = moveVertices(next[row], moved);
          }
        }
        freeze(next);
        chunks[at] = { key: old?.key ?? Symbol(), rows: next };
      }
    }
    return new FeatureSet(chunks, undefined, { next: 0 }, wire.size, positions).data;
  }

  // Compare two values directly. No log to drain or parent to retain.
  #diff(before: FeatureSet, replaced?: Map<IndexedFeature, IndexedFeature>): Change {
    const upsert: IndexedFeature[] = [];
    const remove: string[] = [];
    if (this === before) return { kind: 'patch', upsert, remove };
    const limit = Math.max(8, this.size / 4);
    if (Math.abs(this.size - before.size) > limit) return { kind: 'replace' };

    // Only index rows in changed chunks. Unchanged chunks anchor the order
    // even after a split or the deletion of a whole chunk.
    const sameLayout = this.#positions === before.#positions;
    const old = new Map<Id, { pos: number; row: IndexedFeature }>();
    for (let i = 0; i < before.#chunks.length; ++i) {
      const chunk = before.#chunks[i];
      const at = sameLayout ? i : this.#positions.get(chunk.key);
      if (at !== undefined && this.#chunks[at] === chunk) continue;
      // A sparse edit can touch hundreds of blocks but only one row per
      // block. A shared row at the same offset already has a known match.
      const next = at === undefined ? undefined : this.#chunks[at].rows;
      const rows = chunk.rows;
      for (let j = 0; j < rows.length; ++j) {
        const row = rows[j];
        if (row === next?.[j]) continue;
        old.set(key(row.id), { pos: i * MAX_ROWS + j, row });
      }
    }

    // Rust preserves retained rows in order, then appends new rows.
    let last = -1;
    for (let i = 0; i < this.#chunks.length; ++i) {
      const chunk = this.#chunks[i];
      const at = sameLayout ? i : before.#positions.get(chunk.key);
      if (at !== undefined && before.#chunks[at] === chunk) {
        if (at * MAX_ROWS <= last) return { kind: 'replace' };
        last = (at + 1) * MAX_ROWS - 1;
        continue;
      }
      const previous = at === undefined ? undefined : before.#chunks[at].rows;
      const rows = chunk.rows;
      for (let j = 0; j < rows.length; ++j) {
        const row = rows[j];
        if (at !== undefined && row === previous?.[j]) {
          // An unchanged row still constrains insertions and moves around it.
          const pos = at * MAX_ROWS + j;
          if (pos <= last) return { kind: 'replace' };
          last = pos;
          continue;
        }
        const id = key(row.id);
        const prior = old.get(id);
        if (!prior) {
          last = Infinity;
          upsert.push(row);
        } else {
          if (prior.pos <= last) return { kind: 'replace' };
          last = prior.pos;
          old.delete(id);
          if (!sameValue(row, prior.row)) {
            upsert.push(row);
            replaced?.set(row, prior.row);
          }
        }
        if (upsert.length > limit) return { kind: 'replace' };
      }
    }
    if (upsert.length + old.size > limit) return { kind: 'replace' };
    for (const id of old.keys()) remove.push(String(id));
    return { kind: 'patch', upsert, remove };
  }
}
