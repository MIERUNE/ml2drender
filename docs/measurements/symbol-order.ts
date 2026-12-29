// Run with two production Wasm builds. See wasm-functions.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';
import { symbolResources } from '../../packages/ml2drender/tests/symbol-resources.ts';

const reverse = Number(process.argv[4] === 'reverse');
const paths = process.argv.slice(2, 4);
assert.equal(paths.length, 2);
if (reverse) paths.reverse();
const modules = paths.map(path => new WebAssembly.Module(readFileSync(path)));
if (reverse) modules.reverse();
const warmup = Number(process.argv[5] ?? 8);
const samples = Number(process.argv[6] ?? 40);
const loadResource = await symbolResources(createMapSession({ wasm: modules[0] }));
const sessions = modules.map(wasm => createMapSession({
  wasm, immutable: true, queryable: true, progressive: false, cache: { ttlMs: Infinity }, loadResource,
}));

// Repeated keys and overlapping glyphs make tie order visible in both pixels and hits.
const features = Array.from({ length: 1024 }, (_, id) => ({
  type: 'Feature' as const, id, properties: { rank: (id * 7) % 5, odd: id % 2 === 1 },
  geometry: { type: 'Point' as const, coordinates: [(id % 32 - 15.5) * 1.1, ((id >> 5) - 15.5) * 1.1] },
}));
const style: StyleSpecification = {
  version: 8, sprite: 'sheet', glyphs: 'fonts/{fontstack}/{range}.pbf',
  sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  layers: [{
    id: 'places', type: 'symbol', source: 'g',
    layout: {
      'symbol-sort-key': ['get', 'rank'], 'icon-image': 'square', 'icon-allow-overlap': true,
      'text-field': 'AAAA', 'text-font': ['Test'], 'text-size': 18, 'text-allow-overlap': true,
    },
    paint: { 'text-color': ['case', ['get', 'odd'], 'blue', 'green'] },
  }],
};

const times: number[][] = [[], []];
const median = (a: number[]) => a.toSorted((x, y) => x - y)[a.length >> 1];
try {
  for (let i = 0; i < warmup + samples; i++) {
    const view = { center: [i % 5 * 0.2, 0] as [number, number], zoom: 3, width: 512, height: 512,
      bearing: [0, 45, -45, 90][i % 4], margin: 0 };
    async function draw(k: number) {
      const session = sessions[k];
      assert.equal((await session.submit({ view, style })).status, 'applied');
      const start = performance.now();
      const frame = await session.render();
      const ms = performance.now() - start;
      assert(frame && !frame.image.isLoading && session.present(frame, () => {}));
      if (i >= warmup) times[k].push(ms);
      const hits = session.presented.getSnapshot()!.queryRenderedFeatures().features.map(f => f.id);
      assert(hits.length > 500);
      return { pixels: frame.image.data, hits };
    }
    const first = (i + Math.floor(i / 20) + reverse) % 2;
    assert.deepEqual(await draw(first), await draw(1 - first));
  }
  console.log(JSON.stringify({ ms: times.map(median),
    pairedPercent: median(times[0].map((t, i) => (times[1][i] / t - 1) * 100)) }));
} finally {
  for (const session of sessions) session.dispose();
}
