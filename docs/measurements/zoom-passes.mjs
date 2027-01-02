// Isolate bucket reuse from per-frame drawing on the same decoded Berlin tiles.
// Run with Node 26 after build:wasm:webgpu. No network, canvas or GPU device.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { Core } from '../../examples/webgpu-prototype/src/core.ts';
import { createWasmMemory, wasmLimit } from '../../packages/ml2drender/src/wasm-memory.ts';

const module = new WebAssembly.Module(readFileSync('packages/ml2drender/wasm/ml2drender_webgpu.wasm'));
const tiles = new Map();
for (const x of [8802, 8803]) for (const y of [5374, 5375]) {
  const name = `14-${x}-${y}.mvt`;
  tiles.set(name, { bytes: readFileSync('fixtures/render/assets/tiles/' + name) });
}
const center = [360 * 8803 / 16384 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / 16384))) * 180 / Math.PI];
const view = { center, zoom: 14.9, width: 768, height: 768, bearing: 12 };
const style = {
  version: 8, sources: { s: { type: 'vector', tiles: ['{z}-{x}-{y}.mvt'], maxzoom: 14 } },
  layers: ['landuse', 'water', 'building', 'road'].map(name => ({
    id: name, type: name === 'road' ? 'line' : 'fill', source: 's', 'source-layer': name,
    paint: name === 'road' ? { 'line-width': 2 } : { 'fill-color': '#98a', 'fill-opacity': 0.6 },
  })),
};
function replay(mode, reference) {
  const limit = wasmLimit(module, 128 << 20);
  const memory = createWasmMemory(module, limit);
  const { exports: w } = new WebAssembly.Instance(module, { env: { memory }, ml2drender: {
    word_starts() { throw new Error('unexpected text'); },
  } });
  assert(w.init_memory_limit(limit));
  const core = new Core({ ...w, renderer_new(...args) {
    const handle = w.renderer_new(...args);
    w.renderer_set_keep_buckets(handle, Number(mode !== 'rebuild'));
    return handle;
  } }, style, view, false);
  const images = [], planning = [], drawing = [];
  let requests = 0;
  for (let i = -10; i < 40; i++) {
    const start = performance.now();
    core.setView({ ...view, zoom: 14.9 - 0.01 * i });
    core.provide(url => { requests++; return tiles.get(url) ?? null; });
    const ready = performance.now();
    const frame = mode === 'commands' ? core.gpuFrame() : core.render();
    const end = performance.now();
    frame.hits.free();
    if (i < 0) { requests = 0; continue; }
    planning.push(ready - start);
    drawing.push(end - ready);
    if (reference) assert.equal(Buffer.compare(reference[i], frame.bytes), 0);
    else if (mode === 'keep') images.push(frame.bytes);
  }
  const median = values => values.sort((a, b) => a - b)[20].toFixed(3);
  console.log(mode, 'planning ms', median(planning), 'frame ms', median(drawing), 'requests', requests);
  assert.equal(requests, 0);
  core.free();
  return images;
}
replay('rebuild', replay('keep'));
replay('commands');
