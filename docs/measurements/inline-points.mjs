// Run each sample in a fresh Node process. See inline-points.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createWasmMemory } from '../../packages/ml2drender/src/wasm-memory.ts';

const [binary, countArg, limitArg = '2048', extra] = process.argv.slice(2);
assert(extra === undefined || extra === 'pin');
const count = Number(countArg);
assert(Number.isSafeInteger(count) && count > 800);
const limit = Number(limitArg) * 2 ** 20;

// Keep 401 points in the same viewport as the source grows.
function point(_, id) {
  const coordinates = id === Math.floor(count / 2) ? [0.008, -0.011]
    : id < 400 ? [0.0015 + (id % 20) * 0.001, -0.0015 - Math.floor(id / 20) * 0.001]
    : [1 + id % 150, Math.floor(id / 150) % 140 - 70];
  return { type: 'Feature', id, properties: {}, geometry: { type: 'Point', coordinates } };
}

const features = Array.from({ length: count }, point);
const style = {
  version: 8,
  sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  layers: [{ id: 'points', type: 'circle', source: 'g', paint: { 'circle-radius': 4 } }],
};
if (extra === 'pin') {
  const geometry = { type: 'Point', coordinates: [0.011, -0.011] };
  style.sources.edit = { type: 'geojson', data: { type: 'Feature', id: 'pin', properties: {}, geometry } };
  style.layers.push({ id: 'edit', type: 'circle', source: 'edit', paint: { 'circle-color': 'red' } });
}
const bytes = Buffer.from(JSON.stringify(style));
const module = new WebAssembly.Module(readFileSync(binary));
const memory = createWasmMemory(module, limit);
const w = new WebAssembly.Instance(module, { env: { memory } }).exports;
assert.equal(w.init_memory_limit(limit), 1);
const ptr = w.alloc(bytes.length);
assert(ptr);
new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
const start = process.threadCpuUsage();
const r = w.renderer_new_checked(ptr, bytes.length, 0.011, -0.011, 14, 0, 512, 512, 1, 0, 0);
const { user, system } = process.threadCpuUsage(start);
assert(r);
w.dealloc(ptr, bytes.length);
assert.equal(w.renderer_needs(r), 0);
assert(w.renderer_render(r, 0));
assert.equal(w.out_len(), 512 ** 2 * 4);
const rgba = new Uint8Array(memory.buffer, w.out_ptr(), w.out_len());
assert(rgba.some(byte => byte !== 0));
if (extra === 'pin') assert.equal(rgba[(256 * 512 + 256) * 4], 255);
console.log(JSON.stringify({ count, extra, bytes: bytes.length, cpuMs: (user + system) / 1000,
  wasmMiB: memory.buffer.byteLength / 2 ** 20 }));
w.renderer_free(r);
