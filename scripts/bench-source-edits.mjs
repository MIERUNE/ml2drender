// Compare two release modules or two modules instrumented with source-heap.rs.
// node scripts/bench-source-edits.mjs base.wasm head.wasm
import { createWasmMemory } from '../packages/ml2drender/src/wasm-memory.ts';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';

function load(path) {
  const bytes = readFileSync(path);
  const module = new WebAssembly.Module(bytes);
  const w = new WebAssembly.Instance(module, { env: { memory: createWasmMemory(module) }, ml2drender: { word_starts: () => 0 } }).exports;
  console.log(path, bytes.length, gzipSync(bytes, { level: 9 }).length);
  return w;
}
const [base, head] = process.argv.slice(2).map(load);
assert.equal(typeof base.live_bytes, typeof head.live_bytes);
const counted = !!base.live_bytes;

const points = n => ({
  type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({length: n}, (_, i) => ({
    type: 'Feature', id: i, properties: { rank: i % 8 },
    geometry: { type: 'Point', coordinates: [(i % 31) / 100, (i % 13) / 100] },
  })) },
});
const dot = { id: 'dots', type: 'circle', source: 's', paint: { 'circle-color': 'red' } };
const cluster = {
  ...points(64), cluster: true, filter: ['>=', ['get', 'rank'], 2],
  clusterProperties: { sum: ['+', ['get', 'rank']], best: ['max', ['get', 'rank']] },
};
const vector = {
  type: 'vector', url: 'test://metadata', tiles: ['test://tiles/{z}/{x}/{y}'],
  maxzoom: 14, promoteId: { roads: 'fid' },
};
const cases = [
  ['point', points(1), dot, 300],
  ['expressions', { ...cluster, data: 'test://points' }, dot, 300],
  ['cluster', cluster, dot, 100],
  ['collection', points(1000), dot, 10],
  ['vector', vector, {id: 'roads', type: 'line', source: 's', 'source-layer': 'roads'}, 300],
];
const median = values => values.sort((a, b) => a - b)[values.length >> 1];
const empty = { version: 8, sources: {}, layers: [] };

function prepare(w, source, layer) {
  function input(value) {
    const data = Buffer.from(JSON.stringify(value));
    const ptr = w.alloc(data.length);
    if (!ptr && data.length) throw new RangeError("Cannot allocate Wasm input");
    new Uint8Array(w.memory.buffer, ptr, data.length).set(data);
    return [ptr, data.length];
  }
  const start = input(empty);
  const full = input({version: 8, sources: {s: source}, layers: [layer]});
  const patch = input({baseRevision: 0, revision: 1, edits: [
    {type: 'add-source', id: 's', source},
    {type: 'add-layer', id: layer.id, layer},
  ]});
  const output = () => Buffer.from(new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()));
  const create = data => {
    const handle = w.renderer_new(...data, 0, 0, 8, 0, 128, 128, 1, 0, 0);
    if (!handle) throw Error(output().toString());
    return handle;
  };
  function sample(edit, check = false) {
    let handle = edit ? create(start) : 0;
    const before = counted ? w.live_bytes() : performance.now();
    if (edit) {
      if (!w.renderer_apply_layer_edits(handle, ...patch)) throw Error(output().toString());
    } else {
      handle = create(full);
    }
    const delta = counted ? w.live_bytes() - before : (performance.now() - before) * 1000;
    let result;
    if (check) {
      if (w.renderer_needs(handle) === 0) {
        if (!w.renderer_render(handle, 0)) throw Error(output().toString());
        assert.equal(w.out_len(), 128 * 128 * 4);
      }
      result = output();
    }
    w.renderer_free(handle);
    return check ? result : delta;
  }
  return {
    sample,
    free() { for (const input of [start, full, patch]) w.dealloc(...input); },
  };
}

console.log(counted ? 'live bytes' : 'microseconds', 'base, head');
for (const [name, source, layer, repeats] of cases) {
  const pair = [base, head].map(w => prepare(w, source, layer));
  const expected = pair[0].sample(false, true);
  if (source.url || typeof source.data === 'string') {
    assert.equal(expected.toString(), source.url ?? source.data);
  } else {
    assert.ok(expected.some(v => v !== 0), name);
  }
  for (const runner of pair) for (const edit of [true, false]) {
    assert.deepEqual(runner.sample(edit, true), expected);
  }
  for (const edit of [false, true]) {
    const results = [[], []];
    for (let round = 0; round < (counted ? 4 : 12); round++) {
      for (const side of [round % 2, 1 - round % 2]) {
        const samples = [];
        for (let i = 0; i < (counted ? 1 : repeats); i++) samples.push(pair[side].sample(edit));
        if (round >= 3) results[side].push(median(samples));
      }
    }
    console.log(name, edit ? 'add' : 'init', ...results.map(v => median(v).toFixed(counted ? 0 : 2)));
  }
  for (const runner of pair) runner.free();
}
