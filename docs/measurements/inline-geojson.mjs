// Run with Node --no-liftoff and two Wasm files built from the same source tree except for the reader.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession } from '../../packages/ml2drender/src/index.ts';

const paths = process.argv.slice(2);
assert.equal(paths.length, 2, 'Expected baseline.wasm candidate.wasm');
const modules = paths.map(path => new WebAssembly.Module(readFileSync(path)));
const mib = 1024 ** 2;
const cpu = () => {
  const { user, system } = process.threadCpuUsage();
  return (user + system) / 1000;
};
const pos = (x, y) => [
  (8800 + x) * 360 / 16384 - 180,
  Math.atan(Math.sinh(Math.PI * (1 - 2 * (5370 + y) / 16384))) * 180 / Math.PI,
];
const view = { width: 384, height: 384, center: pos(0.5, 0.5), zoom: 14, pixelRatio: 1 };
function points(count) {
  let s = 3971;
  const rand = () => ((s = (Math.imul(s, 1664525) + 1013904223) >>> 0) / 2 ** 32);
  return Array.from({ length: count }, (_, id) => ({
    type: 'Feature', id, properties: {}, geometry: { type: 'Point', coordinates: pos(10 * rand(), 10 * rand()) },
  }));
}

// Each new session owns its instance. Linear memory only grows during its lifetime.
let memory;
const instantiate = WebAssembly.instantiate;
WebAssembly.instantiate = async (...args) => {
  const instance = await instantiate(...args);
  memory = instance.exports.memory;
  return instance;
};

async function draw(wasm, style, limit) {
  memory = undefined;
  const app = createMapSession({
    wasm, queryable: true, immutable: true, progressive: false, memoryLimit: limit, cache: { ttlMs: Infinity },
  });
  try {
    const t = cpu();
    const result = await app.submit({ style, view });
    assert.equal(result.status, 'applied', JSON.stringify(result.diagnostics));
    const frame = await app.render(0);
    const ms = cpu() - t;
    assert.ok(frame && app.present(frame, () => {}));
    const pixels = Buffer.from(frame.image.data);
    assert.ok(pixels.some(Boolean));
    return { pixels, ms, mib: memory.buffer.byteLength / mib };
  } finally {
    app.dispose();
  }
}

for (const count of [100, 10_000, 100_000]) {
  const data = { type: 'FeatureCollection', features: points(count) };
  const style = {
    version: 8, sources: { p: { type: 'geojson', maxzoom: 14, buffer: 128, data } },
    layers: [{ id: 'p', source: 'p', type: 'circle', paint: {
      'circle-radius': 3, 'circle-opacity': 0.6,
      'circle-color': ['case', ['==', ['%', ['id'], 2], 0], '#1199ff', '#ff4466'],
    } }],
  };
  // Ensure even the smallest case draws a point.
  if (count === 100) data.features[0].geometry.coordinates = view.center;
  const reference = await draw(modules[1], style);
  const pairs = [];
  for (let i = 0; i < 18; i++) {
    const pair = [];
    for (const j of i % 2 ? [1, 0] : [0, 1]) {
      const { pixels, ms, mib: peak } = await draw(modules[j], style, 256 * mib);
      assert.ok(reference.pixels.equals(pixels));
      pair[j] = { ms, peak };
    }
    if (i >= 3) pairs.push(pair);
  }
  console.log(JSON.stringify({ count, defaultMiB: reference.mib, pairs }));
}
