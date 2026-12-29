// Node 26, from the repository root. Pass the two browser Wasm paths.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const files = process.argv.slice(2);
assert.equal(files.length, 2, 'Expected baseline.wasm and candidate.wasm');
const modules = files.map(file => new WebAssembly.Module(readFileSync(file)));
const style = JSON.parse(readFileSync('fixtures/render/tests/projection/globe/atmosphere/base/style.json'));
style.sky = { 'atmosphere-blend': 0.8 };
const tiles = new Map();
async function loadResource(url) {
  assert.match(url, /^local:\/\/tiles\/1-[01]-[01]\.satellite\.png$/);
  if (!tiles.has(url)) tiles.set(url, readFileSync('fixtures/render/assets/' + url.slice(8)));
  return tiles.get(url);
}

console.log('motion,pair,frame,zoom,base_us,head_us,base_pages,head_pages');
for (const [motion, start] of [['zoom', 1.31], ['pan', 1.31], ['pan', 2], ['pan', 4]]) {
  const maps = await Promise.all(modules.map(wasm =>
    MapRenderer.init(structuredClone(style), { wasm, loadResource, cache: { ttlMs: Infinity } })));
  for (let pair = -1; pair < 8; pair++) {
    for (let frame = 0; frame < 10; frame++) {
      const zoom = start + (motion === 'zoom' ? frame * 0.1 : 0);
      const center = [36.5 + (motion === 'pan' ? frame * 2 : 0), 19.3];
      const view = { width: 1062, height: 420, pixelRatio: 2, zoom, center };
      const times = [], pixels = [];
      for (const j of ((pair + frame) % 2 ? [0, 1] : [1, 0])) {
        const t = process.threadCpuUsage();
        const image = await maps[j].renderView(view);
        const cpu = process.threadCpuUsage(t);
        times[j] = cpu.user + cpu.system;
        assert(!image.isLoading && !image.isFading);
        pixels[j] = Buffer.from(image.data.buffer, image.data.byteOffset, image.data.byteLength);
      }
      assert(pixels[0].equals(pixels[1]), JSON.stringify({ motion, pair, frame, zoom }));
      if (pair >= 0) {
        const pages = maps.map(r => r.backend.wasm.memory.buffer.byteLength / 65536);
        console.log([motion, pair, frame, zoom.toFixed(2), ...times, ...pages].join(','));
      }
    }
  }
  for (const map of maps) map.dispose();
}
