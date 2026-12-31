// Run with Node --no-liftoff and the Wasm builds described in inline-geojson.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession } from '../../packages/ml2drender/src/index.ts';

const paths = process.argv.slice(2);
assert.ok(paths.length >= 2, 'Expected baseline.wasm [alternatives...] candidate.wasm');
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
    const hits = app.presented.getSnapshot().queryRenderedFeatures().features;
    assert.ok(hits.length);
    return { pixels, hits, ms, mib: memory.buffer.byteLength / mib };
  } finally {
    app.dispose();
  }
}

function input(kind, count) {
  const features = points(count);
  if (count === 100) features[0].geometry.coordinates = view.center;
  if (kind === 'null') features.at(-1).geometry = null;
  if (['mixed', 'lines', 'polygons'].includes(kind)) {
    for (const f of features) {
      const [x, y] = f.geometry.coordinates;
      const b = [x + 0.0004, y], c = [x + 0.0004, y - 0.0003];
      if (kind === 'lines' || (kind === 'mixed' && f.id % 3 === 1)) {
        f.geometry = { type: 'LineString', coordinates: [[x, y], c] };
      } else if (kind === 'polygons' || (kind === 'mixed' && f.id % 3 === 2)) {
        f.geometry = { type: 'Polygon', coordinates: [[[x, y], b, c, [x, y]]] };
      }
    }
  }
  const source = { type: 'geojson', maxzoom: 14, buffer: 128, data: { type: 'FeatureCollection', features } };
  if (kind === 'filtered') source.filter = ['==', ['%', ['id'], 2], 0];
  const layers = [{ id: 'p', source: 'p', type: 'circle', paint: {
    'circle-radius': 3, 'circle-opacity': 0.6,
    'circle-color': ['case', ['==', ['%', ['id'], 2], 0], '#1199ff', '#ff4466'],
  } }];
  if (['mixed', 'lines', 'polygons'].includes(kind)) {
    const only = type => ['==', ['geometry-type'], type];
    layers[0].filter = only('Point');
    layers.unshift(
      { id: 'l', type: 'line', source: 'p', filter: only('LineString') },
      { id: 'f', type: 'fill', source: 'p', filter: only('Polygon') },
    );
  }
  return { version: 8, sources: { p: source }, layers };
}

for (const [kind, count] of [
  ['points', 100], ['points', 10_000], ['points', 100_000], ['null', 100_000],
  ['filtered', 100_000], ['mixed', 100_000], ['lines', 30_000], ['polygons', 30_000],
]) {
  const style = input(kind, count);
  const reference = await draw(modules.at(-1), style);
  const samples = [];
  // Each build runs twice in every position. Compare the whole image and
  // ordered query results outside the timed section, including warm-ups.
  for (let i = -2; i < 2 * modules.length; i++) {
    const round = [];
    for (let j = 0; j < modules.length; j++) {
      const k = (i + j + modules.length) % modules.length;
      global.gc?.();
      const { pixels, hits, ms, mib: peak } = await draw(modules[k], style, 256 * mib);
      assert.ok(reference.pixels.equals(pixels));
      assert.deepEqual(hits, reference.hits);
      round[k] = { ms, peak };
    }
    if (i >= 0) samples.push(round);
  }
  const median = values => {
    values.sort((a, b) => a - b);
    const mid = values.length / 2;
    return (values[mid - 1] + values[mid]) / 2;
  };
  const results = modules.map((_, k) => ({
    ms: median(samples.map(r => r[k].ms)),
    peak: Math.max(...samples.map(r => r[k].peak)),
    ratio: median(samples.map(r => r.at(-1).ms / r[k].ms)),
  }));
  console.log(JSON.stringify({ kind, count, defaultMiB: reference.mib, results, samples }));
}
