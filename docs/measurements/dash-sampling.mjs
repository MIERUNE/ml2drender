// Compare complete frames from the same public Berlin tiles, alternating the render order.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import assert from 'node:assert/strict';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';
import { median } from '../../scripts/bench-report.ts';

const [base, head, order] = process.argv.slice(2);
if (!head || !['normal', 'reverse'].includes(order)) throw new Error('Expected base.wasm head.wasm normal|reverse');
const reverse = Number(order === 'reverse');
const files = reverse ? [head, base] : [base, head];
const modules = files.map(path => new WebAssembly.Module(readFileSync(path)));
const assets = process.env.ML2D_ASSETS ?? 'fixtures/render/assets';
const presets = JSON.parse(readFileSync('examples/browser/src/projjson-presets.json'));
const crs = {
  projjson: presets.find(p => p.label.includes('EPSG:3035')).projjson,
  tileMatrixSet: { origin: [-2e7, 2e7], extentAtZoom0: 2 * Math.PI * 6378137 },
};
const center = [8803 / 16384 * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / 16384))) * 180 / Math.PI];
const loadResource = async url => readFileSync(join(assets, url.slice('local://'.length)));
for (const name of ['dash', 'round', 'square', 'flat-dash', 'flat-round', 'flat-thin', 'flat-solid']) {
  const paint = { 'line-width': 3.75, 'line-color': '#3674b5' };
  if (name === 'flat-thin') paint['line-width'] = 1.5;
  if (name !== 'flat-solid') paint['line-dasharray'] = [2, 1];
  const cap = name.endsWith('round') ? 'round' : name === 'square' ? 'square' : 'butt';
  const style = {
    version: 8,
    sources: { data: { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 } },
    layers: [{ id: 'roads', type: 'line', source: 'data', 'source-layer': 'road', layout: { 'line-cap': cap }, paint }],
  };
  const renderers = [];
  for (const wasm of modules) renderers.push(await MapRenderer.init(style, { wasm, loadResource }));
  if (reverse) renderers.reverse();
  const views = renderers.map(renderer => name.startsWith('flat') ? renderer : renderer.projected(crs));
  const times = [[], []];
  try {
    for (let i = 0; i < 54; i++) {
      const position = [center[0] + (i % 6 - 3) * 0.0002, center[1]];
      const view = { center: position, zoom: 16, width: 512, height: 512, bearing: 15 };
      const pixels = [];
      for (const index of ((i + reverse) % 2 ? [1, 0] : [0, 1])) {
        const start = process.threadCpuUsage();
        const image = await views[index].renderView(view);
        const { user, system } = process.threadCpuUsage(start);
        assert(!image.isLoading);
        if (i >= 6) times[index].push((user + system) / 1000);
        pixels[index] = Buffer.from(image.data);
      }
      assert(pixels[0].equals(pixels[1]), name + ' frame ' + i);
      if (i === 0) assert(pixels[0].some(Boolean), name);
    }
    const delta = median(times[0].map((t, i) => 100 * (times[1][i] / t - 1)));
    console.log(JSON.stringify({ name, ms: times.map(median), delta }));
  } finally {
    for (const renderer of renderers) renderer.dispose();
  }
}
