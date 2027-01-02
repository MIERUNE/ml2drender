// Exercise the actual JSON bridge and GPU frame buffers without a device.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { Core } from '../../examples/webgpu-prototype/src/core.ts';
import { createWasmMemory, wasmLimit } from '../../packages/ml2drender/src/wasm-memory.ts';
import { markWordStarts } from '../../packages/ml2drender/src/words.ts';

const count = Number(process.argv[2] ?? 40000);
const mib = Number(process.argv[3] ?? 128);
const file = process.argv[4] ?? new URL('../../packages/ml2drender/wasm/ml2drender_webgpu.wasm', import.meta.url);
const edits = Number(process.argv[5] ?? 1000);
assert.ok(Number.isSafeInteger(count) && count > 0);
assert.ok(Number.isSafeInteger(edits) && edits >= 0);
const module = await WebAssembly.compile(readFileSync(file));
const limit = wasmLimit(module, mib * 2 ** 20);
const memory = createWasmMemory(module, limit);
const { exports: w } = await WebAssembly.instantiate(module, {
  env: { memory },
  ml2drender: { word_starts: (ptr, len) => markWordStarts(new Uint16Array(memory.buffer, ptr >>> 0, len)) },
});
assert.ok(w.memory === memory && w.init_memory_limit(limit));
function report(phase, info = '') {
  const { heapUsed, arrayBuffers, rss } = process.memoryUsage();
  const mb = n => (n / 2 ** 20).toFixed(2);
  console.log(phase, 'MiB', { wasm: mb(memory.buffer.byteLength), heap: mb(heapUsed), buffers: mb(arrayBuffers), rss: mb(rss) }, info);
}

const crs = {
  type: 'ProjectedCRS', base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257222101 } } },
  conversion: { method: { name: 'Transverse Mercator' }, parameters: [
    ['Latitude of natural origin', 36], ['Longitude of natural origin', 139 + 50 / 60],
    ['Scale factor at natural origin', 0.9999], ['False easting', 0], ['False northing', 0],
  ].map(([name, value]) => ({ name, value })) },
};
const side = Math.ceil(Math.sqrt(count));
const parcel = (id, radius = 6) => {
  const x = -7000 + (id % side - side / 2) * 15;
  const y = -35400 + (Math.floor(id / side) - side / 2) * 15;
  const ring = Array.from({ length: 10 }, (_, i) => {
    const a = (i % 9) / 9 * 2 * Math.PI;
    return [x + radius * Math.cos(a), y + radius * Math.sin(a)];
  });
  return { type: 'Feature', id, properties: { kind: id % 3 }, geometry: { type: 'Polygon', coordinates: [ring] } };
};
const view = { center: [0, 0], width: 1024, height: 1024, zoom: 0 };
const core = new Core(w, {
  version: 8, sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } } },
  layers: [
    { id: 'a', type: 'fill', source: 's', paint: { 'fill-color': ['match', ['get', 'kind'], 0, '#f00', 1, '#0f0', '#00f'] } },
    { id: 'b', type: 'line', source: 's', paint: { 'line-width': 1.5 } },
  ],
}, view);
function camera(dx) {
  const x = -7000 + dx, y = -35400, half = 512 * side * 15 / 1000;
  core.setProjectedView(crs, [x - half, y - half, x + half, y + half], view);
}
function frame(phase) {
  let size;
  const { hits } = core.uploadGpuFrame((header, payload) => {
    assert.deepEqual(header.skipped, []);
    assert.ok(header.draws.length > 0);
    size = payload.byteLength;
    // Consume each write in place, like the immediate WebGPU executor.
    for (const { start, length } of header.writes) {
      const range = payload.subarray(start, start + length);
      assert.equal(range.buffer, memory.buffer);
      assert.equal(range.byteLength, length);
    }
    if (phase) report(phase, size + ' B payload');
  });
  hits.free();
  return size;
}
function* parcels() {
  for (let id = 0; id < count; ++id) yield parcel(id);
}
report('initial');
const base = core.batch({ source: 's', crs: JSON.stringify(crs), features: parcels() });
report('snapshot');
camera(0);
assert.ok(frame('first') > 0);
camera(11.3);
assert.equal(frame('pan'), 0);
let revision = core.batch({ source: 's', base, upsert: [parcel(Math.floor(count / 2), 4)] });
const changed = frame('edit');
assert.ok(changed > 0 && changed < 1024);
// Move across chunks while keeping the number of vertices per parcel fixed.
let max = 0;
for (let i = 0; i < edits; ++i) {
  const id = (i * 7919) % count;
  revision = core.batch({ source: 's', base: revision, upsert: [parcel(id, 4.5 + (i % 13) / 10)] });
  max = Math.max(max, frame());
}
if (edits) {
  report('after ' + edits + ' more edits', max + ' B largest payload');
  assert.ok(max < 1024);
}
core.free();
