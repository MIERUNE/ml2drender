// Run from the repository root after building the standard and cpu-extrusion modules.
import { readFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';
import assert from 'node:assert/strict';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

// For a SIMD comparison the second module has the same features. Run longer
// and require identical pixels even for styles with a building layer.
const sameRendering = process.argv[3] === '--same-rendering';
const warmups = sameRendering ? 8 : 3;
const samples = sameRendering ? 30 : 10;
const variants = ['packages/ml2drender/wasm/ml2drender_wasm.wasm', process.argv[2] ?? 'target/measure-final-buildings.wasm'];
const modules = variants.map(file => {
  const bytes = readFileSync(file);
  console.log(file, bytes.length, gzipSync(bytes, { level: 9 }).length);
  return new WebAssembly.Module(bytes);
});
const tiles = new Map();
for (const x of [8802, 8803]) for (const y of [5374, 5375]) {
  const name = `14-${x}-${y}.mvt`;
  tiles.set(name, readFileSync('fixtures/render/assets/tiles/' + name));
}
const center = [360 * 8803 / 16384 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / 16384))) * 180 / Math.PI];
const berlin = {
  version: 8,
  light: { position: [1.5, 270, 45], 'shadow-intensity': 0.6 },
  sources: { s: { type: 'vector', tiles: ['{z}-{x}-{y}.mvt'], maxzoom: 14 } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': 'white' } },
    { id: 'roads', type: 'line', source: 's', 'source-layer': 'road' },
    { id: 'blocks', type: 'fill-extrusion', source: 's', 'source-layer': 'building',
      paint: { 'fill-extrusion-height': 25, 'fill-extrusion-color': '#acb' } },
  ],
};
async function compare(name, style, view) {
  const results = [];
  for (const wasm of modules) {
    const map = await MapRenderer.init(style, { wasm, memoryLimit: 128 << 20, loadResource: async url => tiles.get(url) ?? null });
    const times = [];
    let data;
    for (let i = 0; i < warmups + samples; i++) {
      const start = performance.now();
      ({ data } = await map.renderView({ ...view, zoom: view.zoom + (i % 2) * 0.01 }));
      if (i >= warmups) times.push(performance.now() - start);
    }
    const memory = map.backend.wasm.memory.buffer.byteLength / 2 ** 20;
    results.push({ data: new Uint32Array(data.buffer, data.byteOffset, data.byteLength / 4),
      ms: times.sort((a, b) => a - b)[samples / 2].toFixed(2), MiB: memory.toFixed(1) });
    map.dispose();
  }
  const changed = results[0].data.reduce((n, pixel, i) => n + Number(results[1].data[i] !== pixel), 0);
  console.log(name, results.map(({ ms, MiB }) => ({ ms, MiB })), changed, 'changed pixels');
  if (sameRendering || name === 'flat control') assert.equal(changed, 0);
  else assert(changed > 0);
}
const view = { center, zoom: 15, width: 1024, height: 1024 };
await compare('flat control', { ...berlin, layers: berlin.layers.slice(0, 2) }, view);
for (const pitch of [0, 60]) await compare('Berlin ' + pitch, berlin, { ...view, pitch });
const fixture = JSON.parse(readFileSync('fixtures/render/tests/fill-extrusion-color/default/style.json'));
await compare('fill-extrusion-color/default', fixture, { center: fixture.center ?? [0, 0], zoom: fixture.zoom, pitch: fixture.pitch, width: 512, height: 256 });
