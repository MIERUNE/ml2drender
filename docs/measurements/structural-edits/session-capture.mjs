// Run from the candidate root with Node 26 after building Wasm. Pass checkout paths
// in comparison order. All checkouts use the same Wasm and must support sourceVersions.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const wasm = await WebAssembly.compile(readFileSync('packages/ml2drender/wasm/ml2drender_wasm.wasm'));
const point = (id, x) => ({
  type: 'Feature', id, properties: {}, geometry: { type: 'Point', coordinates: [x, 0] },
});
const features = Array.from({ length: 50_000 }, (_, i) => point(i, 90));

async function measure(create, mode) {
  const session = create({ wasm, progressive: false, immutable: mode === 'immutable', cache: { ttlMs: Infinity } });
  const times = [];
  try {
    for (let i = 0; i < 29; i++) {
      const edit = mode === 'mutable' || mode === 'immutable';
      const data = { type: 'FeatureCollection', features: edit ? features.with(0, point(0, i % 2)) : features };
      const input = {
        view: { center: [0, 0], zoom: edit ? 2 : 2 + i / 1000, width: 64, height: 64 },
        style: {
          version: 8, sources: { s: { type: 'geojson', data } },
          layers: [{ id: 'dot', type: 'circle', source: 's' }],
        },
        sourceVersions: mode === 'versioned' ? { s: 1 } : undefined,
      };
      const start = performance.now();
      const submitted = session.submit(input);
      const captured = performance.now();
      const result = await submitted;
      const end = performance.now();
      assert.equal(result.status, 'applied');
      if (i === 0) await session.render();
      if (i >= 4) times.push([captured - start, end - start]);
    }
  } finally {
    session.dispose();
  }
  return [0, 1].map(i => times.map(row => row[i]).sort((a, b) => a - b)[12].toFixed(3));
}

console.log('checkout mode median-capture-ms median-submit-ms');
for (const root of process.argv.length > 2 ? process.argv.slice(2) : ['.']) {
  const { createMapSession } = await import(pathToFileURL(resolve(root, 'packages/ml2drender/src/index.ts')));
  for (const mode of ['camera', 'versioned', 'mutable', 'immutable']) {
    console.log(root, mode, ...await measure(createMapSession, mode));
  }
}
