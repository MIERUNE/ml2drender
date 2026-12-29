// Run with Node 26 from a checkout with the GL JS fixtures installed.
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [before, after, zoom] = process.argv.slice(2);
if (!before || !after || !Number.isFinite(Number(zoom))) {
  throw new Error('Expected baseline.wasm candidate.wasm zoom');
}
const modules = [before, after].map(path => new WebAssembly.Module(readFileSync(path)));
const root = new URL('../../fixtures/render/', import.meta.url);
const style = JSON.parse(readFileSync(new URL('tests/projection/globe/raster-planet/style.json', root), 'utf8'));

async function loadResource(url) {
  const file = /^local:\/\/tiles\/(\d+-\d+-\d+\.satellite\.png)$/.exec(url);
  if (!file) throw new Error('Unexpected raster fixture resource');
  return new Uint8Array(readFileSync(new URL('assets/tiles/' + file[1], root)));
}

function median(values) {
  const sorted = values.toSorted((a, b) => a - b);
  const mid = sorted.length >> 1;
  return (sorted[mid] + sorted[sorted.length - 1 - mid]) / 2;
}

for (const [width, height] of [[1062, 420], [512, 384]]) {
  const renderers = await Promise.all(modules.map(wasm =>
    MapRenderer.init(structuredClone(style), { wasm, cache: { ttlMs: Infinity }, loadResource })));
  const times = [];
  for (let frame = 0; frame < 100; frame++) {
    const view = {
      width, height, pixelRatio: 1, center: style.center, bearing: 0,
      zoom: Number(zoom) + 0.105 * Math.sin(0.27 * frame),
    };
    const rgba = [], ms = [];
    for (const index of (frame % 2 ? [1, 0] : [0, 1])) {
      const renderer = renderers[index];
      const start = process.threadCpuUsage();
      const image = await renderer.renderView(view);
      const { user, system } = process.threadCpuUsage(start);
      ms[index] = (user + system) / 1000;
      if (renderer.isLoading) throw new Error('Incomplete frame ' + frame);
      rgba[index] = Buffer.from(image.data);
    }
    if (!rgba[0].equals(rgba[1])) throw new Error('Different RGBA at frame ' + frame);
    if (frame >= 10) times.push(ms);
  }
  const savings = times.map(([a, b]) => 100 * (1 - b / a));
  console.log({
    zoom, width, height, matched: 100,
    medianMs: [0, 1].map(i => median(times.map(pair => pair[i]))),
    savedPercent: median(savings), faster: savings.filter(s => s > 0).length, pairs: times.length,
  });
}
