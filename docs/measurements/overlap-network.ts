// Tiles with and without the default glyph overlap, downloading from the style's own server. See overlap-default.md.
//   node overlap-network.ts <output.json> [pairs] [tiles] [connections]
// `connections` bounds the downloads in progress, e.g. 6 as in a Cloudflare Worker.
// An untimed pass first opens the connections and fills the CDN's nearest cache. The output has every request's time.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [output, pairs = '5', count = '12', connections = 'Infinity'] = process.argv.slice(2);
assert(output, 'usage: node overlap-network.ts <output.json> [pairs] [tiles] [connections]');
const wasm = new WebAssembly.Module(readFileSync(new URL('../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const style = await (await fetch('https://tiles.openfreemap.org/styles/liberty')).json() as any;
const tiles = Array.from({ length: +count }, (_, i) => ({ z: 14, x: 14553 + i % 4, y: 6445 + Math.floor(i / 4), tileSize: 512, pixelRatio: 2 }));
const quantile = (v: number[], q: number) => v.toSorted((a, b) => a - b)[Math.min(v.length - 1, Math.floor(v.length * q))]!;

let open = 0;
const waiting: (() => void)[] = [];
async function connected<T>(download: () => Promise<T>): Promise<T> {
  if (open >= +connections) await new Promise<void>(resolve => waiting.push(resolve));
  else open++;
  try {
    return await download();
  } finally {
    const next = waiting.shift();
    if (next) next(); // Keeps the slot.
    else open--;
  }
}

type Sample = { url: string; ms: number; bytes: number; cache: string | null };
async function run(overlap: false | undefined, ttlMs: number, draws: number) {
  const samples: Sample[] = [], times: number[] = [], images: string[] = [];
  const renderer = await MapRenderer.init(style, {
    wasm, imageDecoder: 'wasm', overlapGlyphs: overlap, cache: { ttlMs, ...ttlMs === 0 && { reuseStyle: true } },
    loadResource: (url, signal) => connected(async () => {
      const start = performance.now();
      const response = await fetch(url, { signal });
      if (!response.ok) throw new Error(`${response.status} ${url}`);
      const data = new Uint8Array(await response.arrayBuffer());
      samples.push({ url, ms: performance.now() - start, bytes: data.length, cache: response.headers.get('cf-cache-status') });
      return data;
    }),
  });
  const cpu = process.cpuUsage(), start = performance.now();
  let next = 0;
  await Promise.all(Array.from({ length: draws }, async () => {
    while (next < tiles.length) {
      const i = next++, begin = performance.now();
      const image = await renderer.renderTile(tiles[i]!);
      times[i] = performance.now() - begin;
      images[i] = createHash('sha1').update(image.data).digest('hex');
    }
  }));
  const wall = performance.now() - start, used = process.cpuUsage(cpu);
  renderer.dispose();
  return { wall, cpu: (used.user + used.system) / 1000, p50: quantile(times, .5), p95: quantile(times, .95), requests: samples.length, hash: images.join(), samples };
}
type Result = Awaited<ReturnType<typeof run>>;

await run(undefined, 0, 4);
await run(false, 0, 1);
const all: object[] = [];
for (const [ttlMs, draws] of [[0, 1], [0, 8], [Infinity, 1], [Infinity, 8]] as const) {
  const off: Result[] = [], on: Result[] = [];
  for (let i = 0; i < +pairs; i++) for (const overlap of i % 2 ? [undefined, false] as const : [false, undefined] as const) {
    (overlap === false ? off : on).push(await run(overlap, ttlMs, draws));
  }
  assert.equal(new Set([...off, ...on].map(r => r.hash)).size, 1, 'pixels differ');
  const ratios = off.map((r, i) => on[i]!.wall / r.wall - 1);
  const samples = [...off, ...on].flatMap(r => r.samples);
  console.log(ttlMs ? 'kept' : 'none', draws, ...(['p50', 'p95', 'wall', 'cpu', 'requests'] as const).map(k =>
    `| ${k} ${quantile(off.map(r => r[k]), .5).toFixed(0)} → ${quantile(on.map(r => r[k]), .5).toFixed(0)}`),
    '| wall per pair', ratios.map(r => (100 * r).toFixed(0) + '%').join(' '),
    '| request ms p50/p95', quantile(samples.map(s => s.ms), .5).toFixed(0), quantile(samples.map(s => s.ms), .95).toFixed(0),
    '| edge', JSON.stringify(samples.reduce<Record<string, number>>((n, s) => ({ ...n, [s.cache ?? 'none']: (n[s.cache ?? 'none'] ?? 0) + 1 }), {})));
  all.push({ ttlMs: ttlMs ? 'kept' : 0, draws, off, on });
}
writeFileSync(output, JSON.stringify(all));
