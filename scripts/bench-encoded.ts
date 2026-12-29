// node scripts/bench-encoded.ts [pairs] after building Wasm and preparing the render fixtures.
// Count CPU on the calling thread from init through an owned file, excluding module compilation and disk I/O.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer, type ImageFormat } from '../packages/ml2drender/src/index.ts';

const pairs = Number(process.argv[2] ?? 21);
assert(Number.isSafeInteger(pairs) && pairs > 0);
const binary = readFileSync(new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url));
const assets = new URL('../fixtures/render/assets/', import.meta.url);
const style = JSON.parse(readFileSync(new URL('styles/bright-v9.json', assets), 'utf8'));
style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };
const files = new Map<string, Uint8Array<ArrayBuffer>>();
async function loadResource(url: string) {
  assert(url.startsWith('local://'));
  if (!files.has(url)) {
    // The fixture has a 1x sprite only. Reuse it at all ratios and
    // match bench.ts for the two missing font stacks.
    const path = decodeURIComponent(url.slice(8)).replace('bright-v9@2x', 'bright-v9').replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//,
      'glyphs/Open Sans Semibold,Arial Unicode MS Bold/');
    files.set(url, Uint8Array.from(readFileSync(new URL(path, assets))));
  }
  return files.get(url)!;
}

function median(values: number[]) {
  const sorted = values.toSorted((a, b) => a - b);
  return (sorted[Math.floor((sorted.length - 1) / 2)] + sorted[Math.floor(sorted.length / 2)]) / 2;
}

async function compare(pixelRatio: number, format: ImageFormat) {
  const tile = { z: 14, x: 8803, y: 5375, tileSize: 512, pixelRatio };
  // Separate shared instances so one path's high-water mark cannot hide the other's.
  function runner(direct: boolean) {
    const wasm = new WebAssembly.Module(binary);
    return async () => {
      const start = process.threadCpuUsage();
      const r = await MapRenderer.init(style, { wasm, loadResource, cache: { ttlMs: 0 } });
      let file: Uint8Array;
      const init = process.threadCpuUsage(start);
      let drawn = init;
      if (direct) file = await r.renderEncoded(tile, format);
      else {
        const image = await r.renderTile(tile);
        drawn = process.threadCpuUsage(start);
        file = await (format === 'png' ? image.toPng() : format === 'webp' ? image.toWebp() : image.toJpeg(format.jpeg));
      }
      const { user, system } = process.threadCpuUsage(start);
      const { memory } = (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm;
      r.dispose();
      const ms = (user + system) / 1000;
      const initMs = (init.user + init.system) / 1000;
      const drawMs = (drawn.user + drawn.system) / 1000 - initMs;
      return { file, ms, initMs, drawMs, encodeMs: ms - initMs - drawMs, mib: memory.buffer.byteLength / 2 ** 20 };
    };
  }
  const raw = runner(false), direct = runner(true);
  const before: number[] = [], after: number[] = [];
  const init: number[] = [], draw: number[] = [], encode: number[] = [];
  let memory = '';
  for (let i = -5; i < pairs; i++) {
    const [a, b] = i % 2 ? [await raw(), await direct()] : [await direct(), await raw()].reverse();
    assert.deepEqual(a.file, b.file);
    if (i < 0) continue;
    init.push(a.initMs);
    draw.push(a.drawMs);
    encode.push(a.encodeMs);
    before.push(a.ms);
    after.push(b.ms);
    memory = [a.mib, b.mib].map(n => n.toFixed(2)).join(' → ');
  }
  const delta = median(after.map((ms, i) => ms / before[i] - 1));
  console.log(512 * pixelRatio, format, 'init/draw/encode', [init, draw, encode].map(v => median(v).toFixed(2)).join('/'),
    'ms, total', [median(before), median(after)].map(n => n.toFixed(2)).join(' → '),
    'ms, paired', (100 * delta).toFixed(1) + '%, Wasm MiB', memory);
}

for (const ratio of [1, 2, 4]) {
  for (const format of ['png', 'webp', { jpeg: 85 }] as const) await compare(ratio, format);
}
