// Include GeoJSON indexing in the measurement by timing setup through the first frame.
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';
import { median } from '../../scripts/bench-report.ts';

const paths = process.argv.slice(2);
if (paths.length !== 2) throw new Error('Expected baseline.wasm candidate.wasm');
const modules = paths.map(path => new WebAssembly.Module(readFileSync(path)));
const view = { center: [0, 0], zoom: 0, width: 512, height: 512 };
const points = Array.from({ length: 10000 }, (_, i) => ({
  type: 'Point', coordinates: [(i % 100 - 50) * 1.5, (Math.floor(i / 100) - 50) * 1.2],
}));
const feature = geometry => ({ type: 'Feature', properties: { key: 42 }, geometry });
const collection = feature({ type: 'GeometryCollection', geometries: points.slice(0, 512) });
const data = { type: 'FeatureCollection', features: points.map(feature) };

for (const [name, source] of [
  ['collection', { data: collection }], ['points', { data }], ['clusters', { data, cluster: true }],
]) {
  const style = {
    version: 8, sources: { points: { type: 'geojson', ...source } },
    layers: [{ id: 'dots', source: 'points', type: 'circle', paint: { 'circle-radius': 1 } }],
  };
  const times = [];
  for (let round = 0; round < 26; round++) {
    const rgba = [], ms = [];
    for (const index of (round % 2 ? [1, 0] : [0, 1])) {
      const start = process.threadCpuUsage();
      const renderer = await MapRenderer.init(style, { wasm: modules[index] });
      const image = await renderer.renderView(view);
      const { user, system } = process.threadCpuUsage(start);
      ms[index] = (user + system) / 1000;
      rgba[index] = Buffer.from(image.data);
      renderer.dispose();
    }
    if (!rgba[0].some(Boolean) || !rgba[0].equals(rgba[1])) throw new Error('Empty or different RGBA for ' + name);
    if (round >= 5) times.push(ms);
  }
  console.log(name, {
    medianMs: [0, 1].map(index => median(times.map(pair => pair[index]))),
    pairedChangePercent: median(times.map(([a, b]) => 100 * (b / a - 1))),
  });
}
