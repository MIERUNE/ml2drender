// CPU projected parcel edits. Run with Node after building the standard Wasm module.
// node scripts/bench-cpu-batch.mjs path/to/ml2drender_wasm.wasm [count]
import {strict as assert} from 'node:assert';
import {readFileSync} from 'node:fs';
import {createWasmMemory} from '../packages/ml2drender/src/wasm-memory.ts';

const module = new WebAssembly.Module(readFileSync(process.argv[2]));
const count = Number(process.argv[3] ?? 100_000);
assert(Number.isSafeInteger(count) && count > 0);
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
function run(fresh) {
  const memory = createWasmMemory(module, 128 << 20);
  const w = new WebAssembly.Instance(module, {env: {memory}, ml2drender: {word_starts: () => 0}}).exports;
  assert(w.init_memory_limit(128 << 20));
  const output = () => Buffer.from(memory.buffer, w.out_ptr(), w.out_len());
  function check(result) {
    if (!result) throw Error(output().toString());
    return result;
  }
  function input(value, fn) {
    const bytes = Buffer.from(typeof value === 'string' ? value : JSON.stringify(value));
    const ptr = check(w.alloc(bytes.length));
    try {
      new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
      return check(fn(ptr, bytes.length));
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
  const start = performance.now();
  batch({part: 'begin', crs});
  for (let i = 0; i < count; i += 1024) {
    const features = Array.from({length: Math.min(1024, count - i)}, (_, k) => parcel(i + k, fresh && i + k === id));
    batch({part: 'append', features});
  }
  const base = batch({part: 'commit'});
  const imported = performance.now();
  const before = draw();
  const drawn = performance.now();
  if (fresh) { w.renderer_free(r); return before; }
  batch({base, upsert: [parcel(id, true)]});
  const patched = performance.now();
  const after = draw();
  const end = performance.now();
  assert(!after.equals(before));
  console.log({count, importMs: imported - start, drawMs: drawn - imported, editMs: patched - drawn,
    redrawMs: end - patched, wasmLinearMiB: memory.buffer.byteLength / 2 ** 20});
  w.renderer_free(r);
  return after;
}
assert(run(false).equals(run(true)), 'edited output differs from a fresh render');
