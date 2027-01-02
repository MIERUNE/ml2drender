// Memory while many Tokyo tiles are drawn at once on one renderer. See concurrent-draws.md.
// node concurrent-draws.mjs <directory> [limits] [runs]: resources missing from the directory are downloaded into it.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [directory, limits = '16,32,64,112,172', runs = '3', child] = process.argv.slice(2);
assert.ok(directory, 'usage: node concurrent-draws.mjs <directory> [16,32,64,112,172] [3]');
mkdirSync(directory, { recursive: true });
const styleUrl = 'https://tiles.openfreemap.org/styles/liberty';

async function resource(url) {
  const file = join(directory, url.replace(/[^A-Za-z0-9]/g, '_'));
  if (!existsSync(file)) {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`${response.status} ${url}`);
    writeFileSync(file, new Uint8Array(await response.arrayBuffer()));
  }
  return new Uint8Array(readFileSync(file));
}

// z14 rows by column, in an order that separates neighbors.
const rows = { 14552: [6444, 6452], 14553: [6444, 6452], 14554: [6444, 6451], 14555: [6445, 6450], 14556: [6445, 6449], 14557: [6445, 6448], 14558: [6446, 6447] };
const real = Object.entries(rows).flatMap(([x, [from, to]]) =>
  Array.from({ length: to - from + 1 }, (_, i) => ({ x: Number(x), y: from + i })));
const order = tile => (tile.x * 7919 + tile.y * 104729) % 1009;
real.sort((a, b) => order(a) - order(b));
// Four copies of the 43 tiles at other coordinates, so that each has its own data in the cache.
const tiles = [0, 1, 2, 3].flatMap(copy => real.map(({ x, y }) => ({ z: 14, x: x - 64 * copy, y, tileSize: 512 })));
const original = url => url.replace(/\/14\/(\d+)\//, (_, x) => `/14/${14552 + (Number(x) - 14552 + 192) % 64}/`);

async function run(limit, ttlMs) {
  const module = new URL('../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url);
  let requests = 0, seed = 1;
  const random = () => (seed = seed * 16807 % 2147483647) / 2147483647;
  const style = JSON.parse(Buffer.from(await resource(styleUrl)).toString());
  const map = await MapRenderer.init(style, {
    wasm: new WebAssembly.Module(readFileSync(module)), cache: { ttlMs },
    async loadResource(url) {
      requests++;
      await sleep(15 + 45 * random());
      return resource(original(url));
    },
  });
  const images = [], start = performance.now();
  let next = 0, failed = 0;
  await Promise.all(Array.from({ length: limit }, async () => {
    while (next < tiles.length) {
      const i = next++;
      try {
        images[i] = createHash('sha1').update(await map.renderEncoded(tiles[i], 'png')).digest('hex');
      } catch {
        failed++;
      }
    }
  }));
  return {
    mib: map.backend.wasm.memory.buffer.byteLength / 2 ** 20, failed, requests,
    seconds: (performance.now() - start) / 1000,
    hash: createHash('sha1').update(images.join()).digest('hex'),
  };
}

if (child) {
  console.log(JSON.stringify(await run(Number(limits), child === 'cache' ? Infinity : 0)));
} else {
  // A fresh process per run: Wasm memory never shrinks. The first run also fills the directory.
  const start = (limit, mode) => JSON.parse(execFileSync(process.execPath,
    [fileURLToPath(import.meta.url), directory, limit, '1', mode], { encoding: 'utf8', maxBuffer: 2 ** 24 }));
  const expected = start('16', 'cache').hash;
  console.log('limit | cache | MiB | failed of', tiles.length, '| requests | seconds');
  for (const mode of ['cache', 'none']) for (const limit of limits.split(',')) {
    const results = Array.from({ length: Number(runs) }, () => start(limit, mode));
    for (const result of results) if (!result.failed) assert.equal(result.hash, expected, 'pixels differ');
    const range = key => { const v = results.map(r => r[key]).sort((a, b) => a - b); return v[0].toFixed(1) + '–' + v.at(-1).toFixed(1); };
    console.log(limit, '|', mode, '|', range('mib'), '|', range('failed'), '|', range('requests'), '|', range('seconds'));
  }
}
