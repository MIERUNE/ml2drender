// Offline controls for pan-regions.md. Neither scene uses an incremental renderer.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { setImmediate } from 'node:timers/promises';
import { ContinuousRenderer } from '../../packages/ml2drender/internal/continuous.ts';
import { center } from '../../examples/browser/replay/trajectory.ts';

const wasm = await WebAssembly.compile(readFileSync('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'));
let clock = 0;
performance.now = () => clock;
const options = {
  wasm, cache: { ttlMs: Infinity }, symbolFadeDuration: 180,
  onInvalidate() {}, onError(error: unknown) { throw error; },
};

function timings(ms: number[]) {
  const sorted = ms.toSorted((a, b) => a - b);
  return { p50: sorted[Math.ceil(ms.length * .5) - 1], p95: sorted[Math.ceil(ms.length * .95) - 1] };
}

async function berlin(background: boolean) {
  const assets = 'fixtures/render/assets';
  const style = JSON.parse(readFileSync(join(assets, 'styles/bright-v9.json'), 'utf8'));
  style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };
  if (background) style.layers = style.layers.slice(0, style.layers.findIndex((l: {type: string}) => l.type === 'symbol'));
  const r = await ContinuousRenderer.init(style, {
    ...options,
    async loadResource(url) {
      assert(url.startsWith('local://'));
      const path = decodeURIComponent(url.slice(8))
        .replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//, 'glyphs/Noto Sans Regular/');
      return readFileSync(join(assets, path));
    },
  });
  const width = 1660, height = 1440, zoom = 15.25;
  async function draw(dx: number) {
    clock += 16.67;
    return (await r.renderView({ width, height, zoom, pixelRatio: 1, bearing: 0,
      center: [center[0] + dx * 360 / (512 * 2 ** zoom), center[1]] })).data;
  }
  // Compare each new pixel to the previous pixel eight columns to its right.
  function compare(a: Uint8ClampedArray, b: Uint8ClampedArray) {
    let pixels = 0, maxDelta = 0;
    const old = new Uint32Array(a.buffer, a.byteOffset, width * height);
    const next = new Uint32Array(b.buffer, b.byteOffset, width * height);
    for (let y = 0; y < height; y++) for (let x = 0; x < width - 8; x++) {
      const i = y * width + x;
      if (old[i + 8] === next[i]) continue;
      pixels++;
      for (let j = i * 4; j < i * 4 + 4; j++) maxDelta = Math.max(maxDelta, Math.abs(a[j + 32] - b[j]));
    }
    return { pixels, maxDelta };
  }
  for (let i = 0; i < 15; i++) {
    await draw(i % 2 * 8);
    await setImmediate();
  }
  assert(!r.isLoading);
  clock += 300;
  const times: number[] = [], overlap = [];
  for (let round = 0; round < 3; round++) {
    let previous = await draw(0);
    for (let i = 1; i <= 12; i++) {
      const start = process.hrtime.bigint();
      const current = await draw(i * 8);
      times.push(Number(process.hrtime.bigint() - start) / 1e6);
      if (!round) overlap.push(compare(previous, current));
      previous = current;
    }
  }
  console.log({ background, ...timings(times), overlap, fractional: compare(await draw(0), await draw(8.5)) });
  r.dispose();
}

function varint(n: number) {
  const bytes = [];
  while (n >= 128) {
    bytes.push((n & 127) | 128);
    n >>>= 7;
  }
  return [...bytes, n];
}

const side = 896, zoom = 14.95, tilePixels = 512 * 2 ** (zoom - 14);
const lon = 8802.5 / 16384 * 360 - 180;
const lat = Math.atan(Math.sinh(Math.PI * (1 - 2 * 5374.5 / 16384))) * 180 / Math.PI;
let seed = 16372;
function random() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 2 ** 32;
}

// MVT v2, layer "p", extent 8192. Each feature is a single MoveTo from (0, 0).
const points = Array.from({ length: 100_000 }, () => {
  const u = Math.round(4096 + (random() * 936 - 452) / tilePixels * 8192);
  const v = Math.round(4096 + (random() * side - side / 2) / tilePixels * 8192);
  const geometry = [9, ...varint(u * 2), ...varint(v * 2)];
  const feature = [24, 1, 34, geometry.length, ...geometry];
  return { dx: (u - 4096) * tilePixels / 8192, bytes: Buffer.from([18, feature.length, ...feature]) };
});

async function scene(width: number, features: typeof points) {
  const layer = Buffer.concat([Buffer.from([120, 2, 10, 1, 112, 40, ...varint(8192)]), ...features.map(p => p.bytes)]);
  const tile = Buffer.concat([Buffer.from([26, ...varint(layer.length)]), layer]);
  const renderer = await ContinuousRenderer.init({
    version: 8, sources: { s: { type: 'vector', tiles: ['local://{z}/{x}/{y}.pbf'], maxzoom: 14 } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#eeeeee' } },
      { id: 'points', source: 's', 'source-layer': 'p', type: 'circle',
        paint: { 'circle-radius': 3, 'circle-color': '#2077cc', 'circle-opacity': .65 } },
    ],
  }, {
    ...options,
    async loadResource(url) {
      assert.equal(url, 'local://14/8802/5374.pbf');
      return tile;
    },
  });
  return { renderer, width, count: features.length, times: [] as number[], data: new Uint8ClampedArray(0) };
}

async function density(count: number) {
  const all = points.slice(0, count);
  // Union of the four test strips, padded by four pixels. Outside the timer.
  const candidates = all.filter(p => p.dx >= side / 2 - 4 && p.dx <= side / 2 + 32 + 4);
  const cases = [await scene(side, all), await scene(8, all), await scene(8, candidates)];
  for (let i = 0; i < 48; i++) {
    const shift = (1 + i % 4) * 8;
    for (let j = 0; j < cases.length; j++) {
      const c = cases[(i + j) % cases.length];
      const dx = shift + (side - c.width) / 2;
      const center: [number, number] = [lon + dx * 360 / (512 * 2 ** zoom), lat];
      clock += 16.67;
      const start = process.hrtime.bigint();
      const img = await c.renderer.renderView({ width: c.width, height: side, center, zoom, bearing: 0, pixelRatio: 1, margin: 0 });
      const ms = Number(process.hrtime.bigint() - start) / 1e6;
      if (i >= 8) {
        assert(!img.isLoading);
        c.times.push(ms);
      }
      c.data = img.data;
    }
    if (i >= 8 && i < 12) {
      for (let y = 0; y < side; y++) {
        const end = (y + 1) * side * 4;
        const right = cases[0].data.subarray(end - 32, end);
        for (const c of cases.slice(1)) assert.deepEqual(c.data.subarray(y * 32, y * 32 + 32), right);
      }
    }
    await setImmediate();
  }
  for (const c of cases) {
    console.log({ count, width: c.width, candidates: c.count, ...timings(c.times) });
    c.renderer.dispose();
  }
}

await berlin(false);
await berlin(true);
await density(10_000);
await density(100_000);
