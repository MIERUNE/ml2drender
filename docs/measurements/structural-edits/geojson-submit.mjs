// Usage and fixture details are in geojson-submit.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [base, candidate] = process.argv.slice(2);
if (!candidate) throw new Error('Expected baseline and candidate ml2drender paths');
const moduleAt = (root, name) => import(pathToFileURL(resolve(root, 'packages/ml2drender/src', name)));
const wasm = await WebAssembly.compile(readFileSync(resolve(candidate, 'packages/ml2drender/wasm/ml2drender_wasm.wasm')));
const view = {center: [0, 0], zoom: 4, width: 128, height: 128};
const points = Array.from({length: 10000}, (_, id) => ({
  type: 'Feature', id, properties: {},
  geometry: {type: 'Point', coordinates: [(id + 80) % 160 - 80, (Math.floor(id / 160) + 32) % 64 - 32]},
}));
function style(n, i) {
  const features = points.map((f, j) => j >= n ? f : {
    ...f, geometry: {...f.geometry, coordinates: [f.geometry.coordinates[0] + (i % 2) * 0.5, f.geometry.coordinates[1]]},
  });
  return {
    version: 8, sources: {s: {type: 'geojson', data: {type: 'FeatureCollection', features}}},
    layers: [{id: 'dots', type: 'circle', source: 's'}],
  };
}

async function run(root, n) {
  const {createMapSession} = await moduleAt(root, 'index.ts');
  const {capture, planEdits} = await moduleAt(root, 'snapshot.ts');
  const {serializeStylePatch} = await moduleAt(root, 'api.ts');
  const a = capture(style(n, 0));
  const b = capture(style(n, 1), a);
  const bytes = Buffer.byteLength(serializeStylePatch(planEdits(a, b), 0));
  const session = createMapSession({wasm, immutable: true, cache: {ttlMs: Infinity}});
  const submit = [], total = [], images = [];
  try {
    for (let i = 0; i < 18; i++) {
      const input = {style: style(n, i), view};
      const start = performance.now();
      const result = await session.submit(input);
      const accepted = performance.now();
      assert.equal(result.status, 'applied');
      const frame = await session.render();
      const end = performance.now();
      if (i >= 3) {
        submit.push(accepted - start);
        total.push(end - start);
        images.push(frame.image.data.slice());
      }
    }
  } finally {
    session.dispose();
  }
  const median = times => +times.sort((a, b) => a - b)[7].toFixed(2);
  console.log(root, n, bytes, median(submit), median(total));
  return images;
}

const order = process.argv[4] === 'reverse' ? [candidate, base] : [base, candidate];
for (const n of [1, 1000, 2500, 5000, 10000]) {
  assert.deepEqual(await run(order[0], n), await run(order[1], n));
}
