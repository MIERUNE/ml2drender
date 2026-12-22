// Run from the repository root with Node 26 and two browser modules.
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const files = process.argv.slice(2);
if (files.length !== 2) throw new Error('Expected baseline.wasm and candidate.wasm');

const features = Array.from({ length: 108 }, (_, i) => {
  const x = 129 + 2 * (i % 12), y = 26 + 2 * Math.floor(i / 12);
  const ring = [[x, y], [x + 1, y], [x + 1, y + 1], [x, y + 1], [x, y]];
  return { type: 'Feature', properties: {}, geometry: { type: 'Polygon', coordinates: [ring] } };
});
const style = {
  version: 8,
  projection: { type: 'globe' },
  sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  layers: [
    { id: 'fill', type: 'fill', source: 'g' },
    { id: 'round', type: 'fill', source: 'g', paint: { 'fill-rounded-corner-distance': 10000 } },
    { id: 'line', type: 'line', source: 'g' },
  ],
};

const renderers = await Promise.all(files.map(async file => {
  const wasm = await WebAssembly.compile(readFileSync(file));
  return MapRenderer.init(style, { wasm, cache: { ttlMs: Infinity, tiles: 'lru' } });
}));
console.log('frame,base_MiB,candidate_MiB');
for (let i = 0; i < 120; i++) {
  const view = { center: [140.57, 34.32], zoom: 2.87 + 0.105 * Math.sin(0.27 * i), width: 512, height: 320 };
  const [a, b] = await Promise.all(renderers.map(r => r.renderView(view)));
  if (!Buffer.from(a.data).equals(Buffer.from(b.data))) throw new Error('Different RGBA at frame ' + i);
  if (!a.data.some(x => x !== 0)) throw new Error('Empty frame ' + i);
  // Read the backend's linear memory for this diagnostic only.
  if (i % 24 === 0 || i === 119) {
    console.log([i, ...renderers.map(r => r.backend.wasm.memory.buffer.byteLength / 1048576)].join(','));
  }
}
