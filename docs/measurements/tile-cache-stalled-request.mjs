// One request stays open while 160 other tiles are drawn on the same renderer. Reads the vector
// tiles of `pnpm fixtures`. See tile-cache-budget.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const root = new URL('../../', import.meta.url);
const wasm = new WebAssembly.Module(readFileSync(process.argv[2] ?? new URL('packages/ml2drender/wasm/ml2drender_wasm.wasm', root)));
const tiles = ['14-8802-5374', '14-8803-5375', '14-8803-5374', '14-8802-5375']
  .map(name => readFileSync(new URL(`fixtures/render/assets/tiles/${name}.mvt`, root)));
const sourceLayers = ['landuse', 'landuse_overlay', 'water', 'waterway', 'building', 'road', 'admin'];
const style = {
  version: 8,
  sources: { s: { type: 'vector', tiles: ['{z}/{x}/{y}'], maxzoom: 14 } },
  layers: [
    ...sourceLayers.map((name, i) => ({
      id: 'fill-' + name, type: 'fill', source: 's', 'source-layer': name,
      filter: ['==', ['geometry-type'], 'Polygon'], paint: { 'fill-color': `hsl(${i * 30},50%,70%)` },
    })),
    ...sourceLayers.map((name, i) => ({
      id: 'line-' + name, type: 'line', source: 's', 'source-layer': name,
      paint: { 'line-color': `hsl(${i * 30},50%,40%)`, 'line-width': 2 },
    })),
  ],
};

async function run(stall, expected) {
  const gate = Promise.withResolvers();
  let loads = 0;
  const map = await MapRenderer.init(style, {
    wasm, cache: { ttlMs: Infinity },
    async loadResource(url) {
      if (loads++ === 0 && stall) await gate.promise;
      const [, x, y] = url.split('/').map(Number);
      return tiles[(x % 2) + 2 * (y % 2)];
    },
  });
  const draw = i => map.renderTile({ z: 14, x: 8000 + i, y: 5000 + (i >> 3), tileSize: 512 });
  const images = [], marks = [], start = performance.now();
  const first = draw(0);
  if (!stall) await first;
  for (let i = 1; i <= 160; i++) {
    images[i] = (await draw(i)).data;
    if ([10, 40, 160].includes(i)) marks.push(`${i}: ${(map.backend.wasm.memory.buffer.byteLength / 2 ** 20).toFixed(1)}`);
  }
  gate.resolve();
  images[0] = (await first).data;
  const ms = (performance.now() - start) / 161;
  const bytes = image => new Uint8Array(image.buffer);
  expected?.forEach((data, i) => assert.equal(Buffer.compare(bytes(data), bytes(images[i])), 0, `tile ${i}`));
  map.dispose();
  console.log(stall ? 'one request open' : 'none open', '| MiB after draw', marks.join(', '), '| requests', loads, '| ms per tile', ms.toFixed(1));
  return images;
}
await run(true, await run(false));
