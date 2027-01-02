// Tiles of the Node package from two checkouts, alternating in one process under simulated latency. See overlap-default.md.
//   node overlap-default-node.ts <directory> <before> <after> [pairs] [filter]
// The directory is the one filled by overlap-default.ts. Run `pnpm build:native` in both checkouts.
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import assert from 'node:assert/strict';
const [directory, before, after, pairs = '3', filter = ''] = process.argv.slice(2);
assert(directory && before && after, 'usage: node overlap-default-node.ts <directory> <before> <after> [pairs] [filter]');
const base = (await import(resolve(before, 'packages/ml2drender-node/src/index.ts'))).MapRenderer;
const head = (await import(resolve(after, 'packages/ml2drender-node/src/index.ts'))).MapRenderer;
const files = new Map<string, Uint8Array>();
const file = (url: string) => { let b = files.get(url); if (!b) { const p = join(directory!, url.replace(/[^A-Za-z0-9]/g, '_')); assert(existsSync(p), url); files.set(url, b = new Uint8Array(readFileSync(p))); } return b; };
const wait = (key: string, m: number) => { const h = createHash('sha1').update(key).digest(); const u = (h.readUInt32BE(0) + 1) / 2 ** 32, v = h.readUInt32BE(4) / 2 ** 32;
  return new Promise(r => setTimeout(r, m * Math.exp(0.6 * Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * v)))); };
const style = JSON.parse(Buffer.from(file('https://tiles.openfreemap.org/styles/liberty')).toString());
const rows: Record<number, [number, number]> = { 14552: [6444, 6452], 14553: [6444, 6452], 14554: [6444, 6451], 14555: [6445, 6450], 14556: [6445, 6449], 14557: [6445, 6448], 14558: [6446, 6447] };
const tiles = Object.entries(rows).flatMap(([x, [a, b]]) => Array.from({ length: b - a + 1 }, (_, i) => ({ z: 14, x: +x, y: a + i, tileSize: 512, pixelRatio: 2 })));
const q = (v: number[], p: number) => v.toSorted((a, b) => a - b)[Math.floor(v.length * p)]!;
async function run(R: any, ttlMs: number, draws: number, latency: number) {
  let requests = 0; const times: number[] = [], images: string[] = [];
  const r = await R.init(style, { cache: { ttlMs }, loadResource: async (url: string) => { requests++; const b = file(url); if (latency) await wait(url, latency); return b; } });
  const cpu = process.cpuUsage(), t0 = performance.now(); let next = 0;
  await Promise.all(Array.from({ length: draws }, async () => { while (next < tiles.length) { const i = next++, t = performance.now(); images[i] = createHash('sha1').update((await r.renderTile(tiles[i])).data).digest('hex'); times[i] = performance.now() - t; } }));
  const u = process.cpuUsage(cpu); r.dispose();
  return { p50: q(times, .5), p95: q(times, .95), wall: performance.now() - t0, cpu: (u.user + u.system) / 1000, requests, hash: images.join() };
}
await run(base, 0, 8, 0); await run(head, 0, 8, 0);
for (const [ttl, draws, lat] of [[0, 1, 50], [0, 8, 50], [Infinity, 1, 50], [Infinity, 8, 50], [0, 1, 0]]) {
  const name = `ttl${ttl} ${draws} ${lat}ms`; if (!new RegExp(filter).test(name)) continue;
  const b: any[] = [], h: any[] = [];
  for (let i = 0; i < +pairs; i++) for (const w of i % 2 ? [1, 0] : [0, 1]) (w ? h : b).push(await run(w ? head : base, ttl, draws, lat));
  assert.equal(new Set([...b, ...h].map(r => r.hash)).size, 1, 'pixels differ');
  console.log(name, ...['p50', 'p95', 'wall', 'cpu', 'requests'].map(k => `| ${k} ${q(b.map(r => r[k]), .5).toFixed(0)} → ${q(h.map(r => r[k]), .5).toFixed(0)}`));
}
