// CPU projected parcel edits. Run with Node after building the standard Wasm module.
// node scripts/bench-cpu-batch.mjs path/to/ml2drender_wasm.wasm [count] [--columns | --columns-first] [--queries] [--thread-cpu]
import {strict as assert} from 'node:assert';
import {readFileSync} from 'node:fs';
import {createWasmMemory} from '../packages/ml2drender/src/wasm-memory.ts';

const module = new WebAssembly.Module(readFileSync(process.argv[2]));
const count = Number(process.argv[3] ?? 100_000);
assert(Number.isSafeInteger(count) && count > 0);
const threadCpu = process.argv.includes('--thread-cpu');
const now = threadCpu ? () => {
  const {user, system} = process.threadCpuUsage();
  return (user + system) / 1000;
} : () => performance.now();
const queries = process.argv.includes('--queries');
const crs = readFileSync(new URL('../crates/epsg/data/6677.json', import.meta.url), 'utf8');
const side = Math.ceil(Math.sqrt(count));
const style = {version: 8, sources: {s: {type: 'geojson', data: {type: 'FeatureCollection', features: []}}}, layers: [
  {id: 'land', type: 'fill', source: 's', paint: {'fill-color': ['case', ['get', 'edited'], '#f00', '#3a8']}},
  {id: 'edges', type: 'line', source: 's', paint: {'line-width': 1}},
]};
const x = -7456, y = -35000;
function parcel(id, edited) {
  const l = x + id % side + (edited ? 0.5 : 0), t = y - Math.floor(id / side);
  return {type: 'Feature', id, properties: {edited}, geometry: {type: 'Polygon',
    coordinates: [[[l, t], [l + 1, t], [l + 1, t - 1], [l, t - 1], [l, t]]]}};
}
// Generate the same squares directly in column order. Keep at most one
// input page live on the host, just like the streamed JSON import.
function columns(start, n, edited) {
  const ids = Buffer.alloc(n * 8);
  const features = Buffer.alloc((n + 1) * 4);
  const paths = Buffer.alloc((n + 1) * 4);
  const xy = Buffer.alloc(n * 5 * 16);
  const flags = Buffer.alloc(n);
  for (let i = 0; i < n; i++) {
    const id = start + i;
    ids.writeDoubleLE(id, i * 8);
    features.writeUInt32LE(i + 1, (i + 1) * 4);
    paths.writeUInt32LE((i + 1) * 5, (i + 1) * 4);
    flags[i] = Number(id === edited);
    const l = x + id % side + (id === edited ? 0.5 : 0), t = y - Math.floor(id / side);
    for (let j = 0; j < 5; j++) {
      const at = (i * 5 + j) * 16;
      xy.writeDoubleLE(l + Number(j === 1 || j === 2), at);
      xy.writeDoubleLE(t - Number(j === 2 || j === 3), at + 8);
    }
  }
  function words(...values) {
    const bytes = Buffer.alloc(values.length * 4);
    values.forEach((v, i) => bytes.writeUInt32LE(v, i * 4));
    return bytes;
  }
  return Buffer.concat([
    Buffer.from('MLC1'), words(1), Buffer.from('s'), Buffer.of(2), words(n, n, n * 5, 1),
    Buffer.of(2), ids, features, paths, xy,
    words(6), Buffer.from('edited'), Buffer.alloc(n, 2), Buffer.of(1), flags,
  ]);
}

function run(fresh, binary) {
  const memory = createWasmMemory(module, 128 << 20);
  const w = new WebAssembly.Instance(module, {env: {memory}, ml2drender: {word_starts: () => 0}}).exports;
  assert(w.init_memory_limit(128 << 20));
  const output = () => Buffer.from(memory.buffer, w.out_ptr(), w.out_len());
  function check(result) {
    if (!result) throw Error(output().toString());
    return result;
  }
  let transferred = 0, insideMs = 0;
  function input(value, fn) {
    const bytes = Buffer.isBuffer(value) ? value : Buffer.from(typeof value === 'string' ? value : JSON.stringify(value));
    transferred += bytes.length;
    const ptr = check(w.alloc(bytes.length));
    try {
      new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
      const start = now();
      const result = check(fn(ptr, bytes.length));
      insideMs += now() - start;
      return result;
    } finally { w.dealloc(ptr, bytes.length); }
  }
  const r = input(style, (p, n) => w.renderer_new(p, n, 0, 0, 0, 0, 512, 512, 1, 0, 0, 0));
  input(crs, (p, n) => w.renderer_set_projected_view(r, p, n, x, y - side, x + side, y, 0, 512, 512, 1, 0, 0));
  function batch(data) {
    input({source: 's', ...data}, (p, n) => w.renderer_batch(r, p, n));
    return output().readUInt32LE();
  }
  function draw() {
    check(w.renderer_render(r, 1));
    assert.equal(w.out_len(), 512 * 512 * 4);
    return Buffer.from(output());
  }
  const id = Math.floor(count / 2);
  transferred = insideMs = 0;
  const start = now();
  batch({part: 'begin', crs});
  for (let i = 0; i < count; i += 1024) {
    const length = Math.min(1024, count - i);
    if (binary) {
      input(columns(i, length, fresh ? id : -1), (p, n) => w.renderer_batch_columns(r, p, n));
    } else {
      const features = Array.from({length}, (_, k) => parcel(i + k, fresh && i + k === id));
      batch({part: 'append', features});
    }
  }
  const base = batch({part: 'commit'});
  const imported = now();
  const stats = {count, clock: threadCpu ? 'cpu' : 'wall', format: binary ? 'columns' : 'json', transferred, insideMs, importMs: imported - start};
  if (queries && !fresh) w.renderer_enable_feature_queries(r);
  const before = draw();
  const drawn = now();
  if (fresh) { w.renderer_free(r); return before; }
  let shown, original;
  function query(index, row) {
    const u = (row % side + 0.5) * 512 / side;
    const v = (Math.floor(row / side) + 0.5) * 512 / side;
    input({bounds: [u, v, u + 0.1, v + 0.1]}, (p, n) => w.feature_index_query(index, p, n));
    return Buffer.from(output());
  }
  if (queries) {
    shown = check(w.renderer_take_feature_index(r));
    const first = now();
    original = query(shown, id);
    const warm = now();
    for (let i = 0; i < 128; i++) query(shown, Math.floor(i * count / 128));
    stats.queryMs = (now() - warm) / 128;
    stats.firstQueryMs = warm - first;
    assert(JSON.parse(original.toString()).some(hit => hit.properties.edited === false));
  }
  transferred = 0;
  const editing = now();
  batch({base, upsert: [parcel(id, true)]});
  const patched = now();
  const editBytes = transferred;
  const after = draw();
  const end = now();
  assert(!after.equals(before));
  if (queries) {
    assert(query(shown, id).equals(original), 'edit changed the displayed index');
    w.feature_index_free(shown);
  }
  console.log({...stats, editBytes, drawMs: drawn - imported, editMs: patched - editing,
    redrawMs: end - patched, wasmLinearMiB: memory.buffer.byteLength / 2 ** 20});
  w.renderer_free(r);
  return {before, after};
}
function replay(binary) {
  const images = run(false, binary);
  assert(images.after.equals(run(true, binary)), 'edited output differs from a full replacement');
  return images;
}
const first = process.argv.includes('--columns-first');
const reference = replay(first);
if (first || process.argv.includes('--columns')) {
  const other = replay(!first);
  assert(other.before.equals(reference.before), 'column import differs from JSON');
  assert(other.after.equals(reference.after), 'column edit differs from JSON');
}
