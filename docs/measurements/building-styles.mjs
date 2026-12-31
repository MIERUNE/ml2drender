// Node 26. Compare two gpu-prototype Wasm builds without an executor or network.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { Core } from '../../examples/webgpu-prototype/src/core.ts';
import { createWasmMemory, wasmLimit } from '../../packages/ml2drender/src/wasm-memory.ts';
import { markWordStarts } from '../../packages/ml2drender/src/words.ts';

const [before, after, tiles = 'fixtures/render/assets/tiles'] = process.argv.slice(2);
if (!after) throw new Error('Usage: node building-styles.mjs before.wasm after.wasm [tile directory]');
async function load(path) {
  const module = await WebAssembly.compile(readFileSync(path));
  const limit = wasmLimit(module, 512 << 20);
  const memory = createWasmMemory(module, limit);
  const { exports: w } = await WebAssembly.instantiate(module, {
    env: { memory },
    ml2drender: { word_starts: (p, n) => markWordStarts(new Uint16Array(memory.buffer, p >>> 0, n)) },
  });
  assert(w.init_memory_limit(limit));
  return w;
}
const paths = [before, after];
const builds = await Promise.all(paths.map(load));
const counted = typeof builds[0].live_bytes === 'function';
assert.equal(counted, typeof builds[1].live_bytes === 'function', 'Use two builds with the same instrumentation');
const lngLat = (x, y) => [360 * x / 16384 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * y / 16384))) * 180 / Math.PI];
const resources = new Map();
for (const x of [8802, 8803]) for (const y of [5374, 5375]) {
  const name = `14-${x}-${y}.mvt`;
  resources.set('local://tiles/' + name, { bytes: readFileSync(`${tiles}/${name}`) });
}
const berlin = {
  source: { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 },
  layer: { 'source-layer': 'building' }, height: ['+', 4, ['%', ['get', 'osm_id'], 30]],
  view: i => ({ center: lngLat(8803 + i * 2 / 1024, 5375), zoom: 15, width: 1024, height: 1024 }),
};
const features = Array.from({ length: 10000 }, (_, i) => {
  const x = 14552.1 + (i % 100) * .008, y = 6451.1 + Math.floor(i / 100) * .008, d = .004;
  const ring = [[x, y], [x + d, y], [x + d, y + d], [x, y + d], [x, y]].map(([a, b]) => lngLat(a, b));
  return { type: 'Feature', id: i + 1, properties: { h: 10 + i % 29 }, geometry: { type: 'Polygon', coordinates: [ring] } };
});
const [lng, lat] = lngLat(14552.5, 6451.5);
const dense = {
  source: { type: 'geojson', data: { type: 'FeatureCollection', features }, buffer: 0, tolerance: 0 },
  height: ['get', 'h'],
  view: i => ({ center: [lng + i * .0004, lat], zoom: 14, width: 1280, height: 860 }),
};
// With scripts/source-heap.rs, count live Rust requests after the command
// packet is released. Hold the frame indexes independently of JS frame bytes.
async function measureHeap(path, style, view, queries) {
  const w = await load(path);
  const live = () => w.live_bytes() >>> 0;
  const initial = live();
  const core = new Core(w, style, view(0), queries);
  const frame = i => {
    core.setView(view(i));
    core.provide(url => {
      assert(resources.has(url), url);
      return resources.get(url);
    });
    const f = core.gpuFrameAt(1e6, 0);
    w.clear_out();
    return f.hits;
  };
  for (let i = 0; i <= 10; i++) frame(i).free();
  const held = Array.from({ length: 8 }, (_, i) => frame(i));
  const bytes = {};
  // Release the oldest first. All snapshots share the same final camera,
  // resident tile set and handle table capacity.
  for (const keep of [8, 2, 1, 0]) {
    while (held.length > keep) held.shift().free();
    bytes[keep] = live() - initial;
  }
  core.free();
  bytes.freed = live() - initial;
  return bytes;
}

const cpu = () => {
  const { user, system } = process.threadCpuUsage();
  return user + system;
};
const median = values => {
  const sorted = values.toSorted((a, b) => a - b);
  const mid = sorted.length >> 1;
  return (sorted[mid] + sorted[mid - 1]) / 2;
};
for (const [name, { source, layer, height, view }] of Object.entries({ berlin, dense })) {
  const style = { version: 8, sources: { s: source }, layers: [{
    id: 'blocks', source: 's', type: 'fill-extrusion', ...layer,
    paint: { 'fill-extrusion-height': height, 'fill-extrusion-color': '#dcd9d5' },
  }] };
  for (const queries of [true, false]) {
    if (counted) {
      for (const path of paths) {
        console.log(JSON.stringify({ name, queries, path, bytes: await measureHeap(path, style, view, queries) }));
      }
      continue;
    }
    const cores = builds.map(w => new Core(w, style, view(0), queries));
    const times = [[], []], picks = [[], []];
    const sample = (f, k, timed) => {
      const ids = [];
      const start = cpu();
      for (let y = 300; y < 700; y += 50) for (let x = 350; x < 800; x += 50) {
        ids.push(f.hits.at(x, y));
      }
      if (timed) picks[k].push((cpu() - start) / ids.length);
      return ids;
    };
    const frame = (k, i, timed) => {
      const core = cores[k];
      core.setView(view(i));
      core.provide(url => {
        assert(resources.has(url), url);
        return resources.get(url);
      });
      const start = cpu();
      const f = core.gpuFrameAt(1e6, 0);
      if (timed) times[k].push(cpu() - start);
      return f;
    };
    // Walk the same path in both sessions. Check the initial upload and the first round trip.
    for (let n = 0; n <= 120; n++) {
      const i = 10 - Math.abs(n % 20 - 10);
      const first = (n + Math.floor(n / 20)) % 2;
      const a = frame(first, i, n > 40), b = frame(1 - first, i, n > 40);
      if (n <= 20) {
        if (!n) assert(a.bytes.length > 10000, 'Empty scene');
        assert(Buffer.from(a.bytes.buffer, a.bytes.byteOffset, a.bytes.length).equals(b.bytes), 'Frame ' + n);
      }
      if (queries) assert.deepEqual(sample(a, first, n > 40), sample(b, 1 - first, n > 40));
      a.hits.free();
      b.hits.free();
    }
    for (const core of cores) core.free();
    console.log({ name, queries, frameMs: times.map(t => median(t) / 1000),
      ...(queries && { warmPointUs: picks.map(median) }) });
    if (!queries) continue;
    // Fresh renderers, warmed modules. Time the first query separately from the frame.
    const cold = [[], []], initial = [[], []];
    for (let n = 0; n < 12; n++) {
      for (const k of [n % 2, 1 - n % 2]) {
        const core = new Core(builds[k], style, view(0), true);
        core.provide(url => resources.get(url));
        const begin = cpu();
        const f = core.gpuFrameAt(1e6, 0);
        const start = cpu();
        initial[k].push(start - begin);
        f.hits.at(512, 512);
        cold[k].push(cpu() - start);
        f.hits.free();
        core.free();
      }
    }
    console.log({ name, firstFrameMs: initial.map(t => median(t) / 1000), firstPointMs: cold.map(t => median(t) / 1000) });
  }
}
