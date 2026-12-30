// Compare the JSON returned by two detached feature indexes before the host parses it.
import { createWasmMemory } from '../../packages/ml2drender/src/wasm-memory.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { median } from '../../scripts/bench-report.ts';

const paths = process.argv.slice(2);
assert.equal(paths.length, 2, 'Expected base.wasm candidate.wasm');
const features = Array.from({ length: 4096 }, (_, id) => ({
  type: 'Feature', id, properties: { label: '地点 ' + id, rank: id % 8 },
  geometry: { type: 'Point', coordinates: [(id % 64 - 32) * 4, (Math.floor(id / 64) - 32) * 2] },
}));
const style = {
  version: 8, sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  layers: [{ id: 'dots', type: 'circle', source: 's', paint: { 'circle-radius': 1 } }],
};

function input(w, json) {
  const bytes = Buffer.from(JSON.stringify(json));
  const ptr = w.alloc(bytes.length);
  if (!ptr) throw new RangeError('Cannot allocate Wasm input');
  new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
  return [ptr, bytes.length];
}

const indexes = paths.map(path => {
  const module = new WebAssembly.Module(readFileSync(path));
  const w = new WebAssembly.Instance(module, { env: { memory: createWasmMemory(module) } }).exports;
  const data = input(w, style);
  const renderer = w.renderer_new(...data, 0, 0, 0, 0, 512, 512, 1, 0, 0);
  w.dealloc(...data);
  assert.ok(renderer);
  w.renderer_enable_feature_queries(renderer);
  assert.equal(w.renderer_needs(renderer), 0);
  assert.equal(w.renderer_render(renderer, 0), 1);
  const index = w.renderer_take_feature_index(renderer);
  assert.ok(index);
  w.clear_out();
  w.renderer_free(renderer);
  return { w, index };
});

for (const [name, bounds, count] of [
  ['point', [256, 256, 256, 256], 256],
  ['box', [224, 224, 288, 288], 8],
  ['viewport', [0, 0, 512, 512], 1],
]) {
  const inputs = indexes.map(({ w }) => input(w, { bounds, layers: ['dots'] }));
  const times = [];
  let hits;
  for (let round = 0; round < 36; round++) {
    const ms = [], outputs = [];
    for (const i of round % 2 ? [1, 0] : [0, 1]) {
      const { w, index } = indexes[i];
      const start = process.threadCpuUsage();
      for (let n = 0; n < count; n++) {
        if (!w.feature_index_query(index, ...inputs[i])) throw new Error('Query failed');
        if (n + 1 < count) w.clear_out();
      }
      const { user, system } = process.threadCpuUsage(start);
      ms[i] = (user + system) / 1000 / count;
      outputs[i] = Buffer.from(new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()));
      w.clear_out();
    }
    assert.ok(outputs[0].equals(outputs[1]), name + ' JSON differs');
    if (!round) {
      hits = JSON.parse(outputs[0]).length;
      assert.ok(hits > 0);
      if (name === 'viewport') assert.equal(hits, features.length);
    }
    if (round >= 5) times.push(ms);
  }
  console.log(name, {
    hits, medianMs: [0, 1].map(i => median(times.map(t => t[i]))),
    pairedChangePercent: median(times.map(([a, b]) => (b / a - 1) * 100)),
    faster: times.filter(([a, b]) => b < a).length,
    wasmPages: indexes.map(({ w }) => w.memory.buffer.byteLength / 65536),
  });
  indexes.forEach(({ w }, i) => w.dealloc(...inputs[i]));
}
for (const { w, index } of indexes) w.feature_index_free(index);
