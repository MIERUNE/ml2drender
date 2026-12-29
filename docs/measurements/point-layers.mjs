// Measure warm draws while moving the camera, including optional feature indexing.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession } from '../../packages/ml2drender/src/index.ts';
import { median } from '../../scripts/bench-report.ts';

const paths = process.argv.slice(2);
assert.equal(paths.length, 2, 'Expected base.wasm candidate.wasm');
const modules = paths.map(path => new WebAssembly.Module(readFileSync(path)));
const features = Array.from({ length: 4096 }, (_, id) => ({
  type: 'Feature', id, properties: { weight: id % 4 },
  geometry: { type: 'Point', coordinates: [(id % 64 - 32) * 4, (Math.floor(id / 64) - 32) * 2] },
}));
const sources = { s: { type: 'geojson', data: { type: 'FeatureCollection', features } } };
const circle = { id: 'dots', source: 's', type: 'circle', paint: { 'circle-radius': 1 } };
const heatmap = weight => ({
  id: 'heat', source: 's', type: 'heatmap', paint: { 'heatmap-radius': 5, 'heatmap-weight': weight },
});
for (const [name, layers, queryable] of [
  ['circles', [circle], false],
  ['indexed circles', [circle], true],
  ['two indexed layers', [circle, { ...circle, id: 'top' }], true],
  ['heatmap', [heatmap(1)], false],
  ['weighted heatmap', [heatmap(['get', 'weight'])], false],
]) {
  const sessions = modules.map(wasm => createMapSession({ wasm, queryable }));
  const style = { version: 8, sources, layers };
  const times = [];
  for (let round = 0; round < 36; round++) {
    const view = { center: [round / 10, 0], zoom: 0, width: 512, height: 512 };
    const ms = [], pixels = [], hits = [];
    for (const i of round % 2 ? [1, 0] : [0, 1]) {
      const session = sessions[i];
      assert.equal((await session.submit({ style, view })).status, 'applied');
      const start = process.threadCpuUsage();
      const frame = await session.render();
      const { user, system } = process.threadCpuUsage(start);
      ms[i] = (user + system) / 1000;
      assert.ok(frame && session.present(frame, () => {}));
      pixels[i] = Buffer.from(frame.image.data);
      if (queryable && (round === 0 || round === 35)) {
        const result = session.presented.getSnapshot().queryRenderedFeatures();
        assert.equal(result.features.length, features.length * layers.length);
        hits[i] = JSON.stringify(result.features);
      }
    }
    assert.ok(pixels[0].some(Boolean) && pixels[0].equals(pixels[1]), name + ' RGBA differs');
    assert.ok(hits[0] === hits[1], name + ' query differs');
    if (round >= 5) times.push(ms);
  }
  for (const session of sessions) session.dispose();
  console.log(name, {
    medianMs: [0, 1].map(i => median(times.map(t => t[i]))),
    pairedChangePercent: median(times.map(([a, b]) => (b / a - 1) * 100)),
    faster: times.filter(([a, b]) => b < a).length,
  });
}
