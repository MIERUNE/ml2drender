// Run with Node 26 and two browser modules built from separate checkouts.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const paths = process.argv.slice(2);
assert.equal(paths.length, 2, 'Expected baseline.wasm and candidate.wasm');
const modules = paths.map(path => new WebAssembly.Module(readFileSync(path)));
const root = new URL('../../fixtures/render/', import.meta.url);
const style = JSON.parse(readFileSync(new URL('tests/projection/globe/atmosphere/base/style.json', root), 'utf8'));
async function loadResource(url) {
  assert.match(url, /^local:\/\/tiles\/1-[01]-[01]\.satellite\.png$/);
  return new Uint8Array(readFileSync(new URL('assets/' + url.slice(8), root)));
}

const cases = [
  ['day-pan', 4, [210, 150]], ['oblique-pan', 4, [38, 117]], ['evening-pan', 4, [90, 90]],
  ['default-pan', 4], ['low-pan', 1.5], ['map-pan', 4, [210, 150]],
  ['wide-pan', 4, [210, 150]], ['wide-evening-pan', 4, [90, 90]],
  ['day-zoom', 1, [210, 150]], ['zoom', 1], ['evening-zoom', 4, [90, 90]],
];
console.log('case,ratio,pair,frame,base_us,head_us,base_pages,head_pages');
for (const pixelRatio of [1, 1.5, 2]) {
  for (const [name, zoom, light] of cases) {
    if (pixelRatio === 1.5 && !['day-pan', 'oblique-pan', 'evening-pan'].includes(name)) continue;
    const doc = structuredClone(style);
    if (light) doc.light = { anchor: name === 'map-pan' ? 'map' : 'viewport', position: [1.5, ...light] };
    const renderers = await Promise.all(modules.map(wasm => MapRenderer.init(structuredClone(doc), {
      wasm, loadResource, cache: { ttlMs: Infinity },
    })));
    const pan = name.endsWith('pan');
    const width = name === 'wide-pan' ? 1062 : name === 'wide-evening-pan' ? 1024 : 512;
    const height = name === 'wide-pan' ? 420 : 512;
    for (let pair = -1; pair < 6; pair++) {
      for (let i = 0; i < 10; i++) {
        const view = { width, height, pixelRatio, center: [pan ? i * 2 : 0, 0], zoom: pan ? zoom : zoom + i * 0.1 };
        const times = [], pixels = [];
        for (const j of (pair + i) % 2 ? [1, 0] : [0, 1]) {
          const start = process.threadCpuUsage();
          const image = await renderers[j].renderView(view);
          const { user, system } = process.threadCpuUsage(start);
          times[j] = user + system;
          assert.equal(image.isLoading, false);
          pixels[j] = Buffer.from(image.data.buffer, image.data.byteOffset, image.data.byteLength);
        }
        assert.ok(pixels[0].equals(pixels[1]), 'RGBA mismatch at ' + [name, pixelRatio, pair, i].join(','));
        const pages = renderers.map(r => r.backend.wasm.memory.buffer.byteLength / 65536);
        if (pair >= 0) console.log([name, pixelRatio, pair, i, ...times, ...pages].join(','));
      }
    }
    for (const renderer of renderers) renderer.dispose();
  }
}
