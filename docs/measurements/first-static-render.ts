// CPU time of a new renderer per tile, with two checkouts taking turns. Run `pnpm build:wasm` in both first.
//   node docs/measurements/first-static-render.ts <base checkout> <head checkout> <style URL or file>
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [base, head, source] = process.argv.slice(2);
const sides = await Promise.all([base, head].map(async root => {
  const dir = resolve(root, 'packages/ml2drender');
  const { MapRenderer } = await import(pathToFileURL(resolve(dir, 'src/index.ts')).href);
  return { MapRenderer, wasm: await WebAssembly.compile(readFileSync(resolve(dir, 'wasm/ml2drender_wasm.wasm'))) };
}));
const style = /^https?:/.test(source) ? await (await fetch(source)).json() : JSON.parse(readFileSync(source, 'utf8'));
delete style.sprite;

// Each response is downloaded once, before the timed runs.
const responses = new Map<string, Promise<Uint8Array | null>>();
const loadResource = async (url: string) => {
  let response = responses.get(url);
  if (!response) {
    response = fetch(url).then(async r => {
      if (r.status === 404) return null;
      assert(r.ok, `${r.status} ${url}`);
      return new Uint8Array(await r.arrayBuffer());
    });
    responses.set(url, response);
  }
  return (await response)?.slice() ?? null;
};
const tiles = Array.from({ length: 8 }, (_, i) => ({ z: 14, x: 14550 + i % 4, y: 6450 + (i >> 2), tileSize: 512 }));
async function draw({ MapRenderer, wasm }: typeof sides[number], tile: typeof tiles[number]) {
  const start = process.threadCpuUsage();
  const renderer = await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 }, loadResource });
  const { data } = await renderer.renderTile(tile);
  renderer.dispose();
  const { user, system } = process.threadCpuUsage(start);
  return { data, ms: (user + system) / 1e3 };
}

for (const tile of tiles) {
  const [a, b] = [await draw(sides[0], tile), await draw(sides[1], tile)];
  assert(Buffer.compare(Buffer.from(a.data), Buffer.from(b.data)) === 0, `Pixels differ at ${tile.x}/${tile.y}`);
}
const times: number[][] = [[], []];
const changes: number[] = [];
for (const end = Date.now() + 20_000; Date.now() < end;) {
  const n = changes.length;
  const ms = [0, 0];
  for (const side of n & 1 ? [1, 0] : [0, 1]) times[side].push(ms[side] = (await draw(sides[side], tiles[n % 8])).ms);
  changes.push(ms[1] / ms[0] - 1);
}
const median = (values: number[]) => values.sort((a, b) => a - b)[values.length >> 1];
console.log(`${changes.length} pairs, ${times.map(t => median(t).toFixed(1)).join(' -> ')} ms, paired ${(median(changes) * 100).toFixed(1)}%`);
