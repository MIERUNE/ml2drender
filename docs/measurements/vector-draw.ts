// Replay identical views in two builds. Only render() is timed. See vector-draw.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, getFrameUpdate, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';

const modules = process.argv.slice(2, 4).map(path => new WebAssembly.Module(readFileSync(path)));
assert.equal(modules.length, 2);
const reverse = Number(process.argv[4] === 'reverse');
const world = 512 * 2 ** 14;
const centerY = (1 - Math.asinh(Math.tan(51.5 * Math.PI / 180)) / Math.PI) / 2;

function at(x: number, y: number): [number, number] {
  const v = centerY + (y - 256) / world;
  return [(x - 256) * 360 / world, Math.atan(Math.sinh(Math.PI * (1 - 2 * v))) * 180 / Math.PI];
}

function shape(id: number, x: number, y: number, kind: number) {
  const d = id % 8 + 4;
  const geometry = kind === 0
    ? { type: 'Polygon' as const, coordinates: [[at(x, y), at(x + d, y), at(x + d, y + d), at(x, y + d), at(x, y)]] }
    : kind === 1
      ? { type: 'LineString' as const, coordinates: [at(x, y), at(x + d, y - d), at(x + d * 2, y)] }
      : { type: 'Point' as const, coordinates: at(x, y) };
  return { type: 'Feature' as const, id, geometry, properties: { r: 1 + id % 4 } };
}

function source(features: ReturnType<typeof shape>[]) {
  return { type: 'geojson' as const, data: { type: 'FeatureCollection' as const, features } };
}

const grid = source(Array.from({ length: 7500 }, (_, i) => shape(i + 1, i * 277 % 513, i * 379 % 509, i % 3)));
const layers: StyleSpecification['layers'] = [
  { id: 'back', type: 'background', paint: { 'background-color': '#efefee' } },
];
for (const source of ['grid', 'moving']) {
  layers.push(
    { id: source + 'fill', type: 'fill', source, filter: ['==', ['geometry-type'], 'Polygon'],
      paint: { 'fill-color': '#b4df66', 'fill-outline-color': '#00aa00' } },
    { id: source + 'line', type: 'line', source, filter: ['==', ['geometry-type'], 'LineString'],
      paint: { 'line-color': '#08599d', 'line-width': ['get', 'r'] } },
    { id: source + 'circle', type: 'circle', source, filter: ['==', ['geometry-type'], 'Point'],
      paint: { 'circle-color': '#cc8166', 'circle-radius': ['get', 'r'], 'circle-opacity': 0.72 } },
  );
}

function style(i: number): StyleSpecification {
  const moving = source([0, 1, 2].map(k => shape(11 + k, 226 + i * 7 % 36 + k * 9, 240 + i * 11 % 23, k)));
  return { version: 8, sources: { grid, moving }, layers };
}

const median = (a: number[]) => a.toSorted((a, b) => a - b)[a.length >> 1];
for (const mode of ['full', 'scroll', 'edit']) for (const queryable of [false, true]) {
  const sessions = modules.map(wasm => createMapSession({
    wasm, immutable: true, queryable, progressive: false, cache: { ttlMs: Infinity },
  }));
  const prior: (symbol | undefined)[] = [];
  const incremental = [0, 0];
  const fixed = style(0);
  const times: number[][] = [[], []];
  try {
    for (let i = 0; i < 88; i++) {
      const center = at(256 + (mode === 'edit' ? 0 : i % 13 * (mode === 'scroll' ? 1 : 0.45)), 256);
      const view = { center, zoom: 14, width: 512, height: 512, margin: 0 };
      const input = { style: mode === 'edit' ? style(i) : fixed, view };
      async function draw(k: number) {
        const s = sessions[k];
        assert.equal((await s.submit(input)).status, 'applied');
        const t = performance.now();
        const frame = await s.render();
        const elapsed = performance.now() - t;
        assert(frame && !frame.image.isLoading && s.present(frame, () => {}));
        if (i >= 8) times[k].push(elapsed);
        const hits = queryable
          ? s.presented.getSnapshot()!.queryRenderedFeatures([[206, 213], [294, 292]]).features.map(f => [f.layer.id, f.id])
          : [];
        if (queryable) assert(hits.length > 0);
        const update = getFrameUpdate(frame.image);
        if (update?.previous) {
          assert.equal(update.previous, prior[k]);
          incremental[k]++;
        }
        prior[k] = update?.token;
        const hint = update && [update.dx, update.dy, update.rects, !!update.previous];
        return { pixels: frame.image.data, hits, hint };
      }
      const first = (i + reverse) % 2;
      assert.deepEqual(await draw(first), await draw(1 - first));
    }
    const changes = times[0].map((ms, i) => (times[1][i] / ms - 1) * 100);
    console.log(JSON.stringify({ mode, queryable, incremental, ms: times.map(median), pairedPercent: median(changes) }));
  } finally {
    for (const s of sessions) s.dispose();
  }
}
