// Compare two Wasm builds with the same session host, alternating which runs first.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';

const modules = process.argv.slice(2, 4).map(path => new WebAssembly.Module(readFileSync(path)));
assert.equal(modules.length, 2);
const view = { center: [0.005, 51.503] as [number, number], zoom: 14, width: 512, height: 512, pixelRatio: 1 };
const median = (values: number[]) => values.toSorted((a, b) => a - b)[values.length >> 1];
const reversed = process.argv[4] === 'reverse';

async function run(points: boolean, queryable: boolean) {
  const sessions = modules.map(wasm => createMapSession({ wasm, progressive: false, queryable, immutable: true }));
  const count = points ? 100_000 : 20_000;
  const columns = points ? 400 : 200;
  const edited = points ? 50200 : 10100;
  function feature(id: number, x: number, y: number, size: number) {
    const geometry = points
      ? { type: 'Point' as const, coordinates: [x, y] }
      : { type: 'LineString' as const, coordinates: [[x, y], [x + 0.00004, y + 0.00004]] };
    return { type: 'Feature' as const, id, properties: { size }, geometry };
  }
  const original = Array.from({ length: count }, (_, i) => feature(
    i + 1, -0.005 + (i % columns) * (0.02 / columns), 51.497 + Math.floor(i / columns) * (0.012 / (count / columns)),
    points ? 2 + i % 5 : 1.5 + i % 4,
  ));
  const layers: StyleSpecification['layers'] = [
    { id: 'bg', type: 'background', paint: { 'background-color': '#fff' } },
    points
      ? { id: 'pts', type: 'circle', source: 'data', paint: { 'circle-radius': ['get', 'size'], 'circle-color': '#2b6cb0' } }
      : { id: 'lines', type: 'line', source: 'data', paint: { 'line-color': '#ed8936', 'line-width': ['get', 'size'] } },
  ];
  const times = sessions.map(() => ({ submit: [] as number[], draw: [] as number[], total: [] as number[] }));
  try {
    for (let step = 0; step < 14; step++) {
      const features = original.slice();
      if (step) features[edited - 1] = feature(edited, 0.005 + step * 0.00005,
        51.503 + (points ? step * 0.00003 : 0), points ? 3 + step % 10 : 2 + step % 8);
      const style: StyleSpecification = {
        version: 8, layers, sources: { data: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
      };
      async function draw(k: number) {
        const session = sessions[k];
        const start = performance.now();
        const submission = await session.submit({ style, view });
        const submitted = performance.now();
        const frame = (await session.render())!;
        const presented = session.present(frame, () => {});
        const end = performance.now();
        assert.equal(submission.status, 'applied');
        assert.equal(presented, true);
        if (step >= 3) {
          times[k].submit.push(submitted - start);
          times[k].draw.push(end - submitted);
          times[k].total.push(end - start);
        }
        const hits = queryable ? session.presented.getSnapshot()!.queryRenderedFeatures([[220, 220], [292, 292]]) : null;
        return { pixels: frame.image.data, hits: hits?.features.map(f => [f.id, f.layer.id]) };
      }
      const first = (step + Number(reversed)) % 2;
      const a = await draw(first);
      const b = await draw(1 - first);
      assert.deepEqual(a.pixels, b.pixels, 'RGBA at step ' + step);
      assert.deepEqual(a.hits, b.hits, 'query at step ' + step);
    }
    for (const [k, t] of times.entries()) {
      console.log(points ? 'circle' : 'line', queryable, k, ...[t.submit, t.draw, t.total].map(v => median(v).toFixed(3)));
    }
  } finally {
    for (const session of sessions) session.dispose();
  }
}

console.log('Layer queryable build submit_ms draw_ms total_ms');
for (const points of [true, false]) for (const queryable of [false, true]) await run(points, queryable);
