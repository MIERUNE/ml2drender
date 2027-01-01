// Compare stationary icon fades with an offline GL JS satellite backdrop.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { ContinuousRenderer } from '../../packages/ml2drender/internal/continuous.ts';

const files = process.argv.slice(2, 4);
const mode = process.argv[4] ?? 'stationary';
assert.ok(files.length === 2 && ['stationary', 'pan'].includes(mode), 'Expected baseline.wasm candidate.wasm [pan]');
const modules = files.map(path => new WebAssembly.Module(readFileSync(path)));
const root = new URL('../../fixtures/render/', import.meta.url);
const style = JSON.parse(readFileSync(new URL('tests/projection/globe/raster-planet/style.json', root), 'utf8'));
style.sprite = 'local://sprites/1x';
style.sources.points = {
  type: 'geojson',
  data: {
    type: 'MultiPoint',
    coordinates: Array.from({ length: 21 }, (_, i) => [15 + (i % 7 - 3) * 8, (Math.floor(i / 7) - 1) * 12]),
  },
};
style.layers.push(
  { id: 'icons', type: 'symbol', source: 'points', minzoom: 2, layout: { 'icon-image': 'icon' } },
  { id: 'overlay', type: 'circle', source: 'points', paint: { 'circle-color': 'green', 'circle-opacity': 0.3 } },
);

async function loadResource(url) {
  assert.match(url, /^local:\/\/(tiles\/\d+-\d+-\d+\.satellite\.png|sprites\/1x(@2x)?\.(png|json))$/);
  return new Uint8Array(readFileSync(new URL('assets/' + url.slice(8), root)));
}

function median(values) {
  const a = values.toSorted((x, y) => x - y);
  const mid = a.length >> 1;
  return (a[mid] + a[a.length - 1 - mid]) / 2;
}

let now = 0;
performance.now = () => now;
for (const [width, height, pixelRatio] of [[512, 384, 1], [1062, 420, 2]]) {
  const renderers = await Promise.all(modules.map(wasm => ContinuousRenderer.init(structuredClone(style), {
    wasm, cache: { ttlMs: Infinity }, symbolFadeDuration: 200, loadResource,
  })));
  const totals = [];
  let frames = 0;
  for (let block = 0; block < 15; block++) {
    const view = { width, height, pixelRatio, center: style.center, zoom: block % 2 ? 2.1 : 1.9 };
    const total = [0, 0];
    let initial;
    for (let step = 0; step < 5; step++) {
      now += 50;
      if (mode === 'pan') view.center = [style.center[0] + frames * 0.1, style.center[1]];
      const pixels = [];
      for (const i of frames % 2 ? [1, 0] : [0, 1]) {
        const start = process.threadCpuUsage();
        const image = await renderers[i].renderView(view);
        const { user, system } = process.threadCpuUsage(start);
        // Include the first draw after the zoom change, which can save the background.
        if (step > 0) total[i] += (user + system) / 1000;
        assert.equal(image.isLoading, false);
        assert.equal(image.isFading, block > 0 && step < 4, 'Unexpected fade state at frame ' + frames);
        pixels[i] = Buffer.from(image.data);
      }
      assert.ok(pixels[0].equals(pixels[1]), 'Different RGBA at frame ' + frames);
      if (step === 0) initial = pixels[0];
      if (mode === 'stationary' && block > 0 && step === 2) assert.ok(!initial.equals(pixels[0]), 'No visible fade');
      frames++;
    }
    if (block >= 3) totals.push(total);
  }
  console.log({
    mode, width, height, pixelRatio, frames,
    fourFrameMs: [0, 1].map(i => median(totals.map(pair => pair[i]))),
    savedPercent: median(totals.map(([a, b]) => 100 * (1 - b / a))),
    faster: totals.filter(([a, b]) => b < a).length, pairs: totals.length,
    linearMiB: renderers.map(r => r.backend.wasm.memory.buffer.byteLength / 1048576),
  });
  for (const r of renderers) r.dispose();
}
