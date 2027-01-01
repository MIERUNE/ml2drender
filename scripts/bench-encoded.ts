// node scripts/bench-encoded.ts [pairs] [--series] after building Wasm and preparing the render fixtures.
// Count CPU on the calling thread from init through an owned file, excluding module compilation and disk I/O.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createCache, MapRenderer, type Tile, type View } from '../packages/ml2drender/src/index.ts';

const args = process.argv.slice(2);
const runSeries = args.includes('--series');
const counts = args.filter(arg => arg !== '--series');
assert(counts.length <= 1, 'Expected [pairs] [--series]');
const pairs = Number(counts[0] ?? (runSeries ? 8 : 21));
assert(Number.isSafeInteger(pairs) && pairs > 0);
const binary = readFileSync(new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url));
const assets = new URL('../fixtures/render/assets/', import.meta.url);
function streets(name: string) {
  const style = JSON.parse(readFileSync(new URL('styles/' + name + '-v9.json', assets), 'utf8'));
  style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };
  return style;
}
const style = streets('bright');
const files = new Map<string, Uint8Array<ArrayBuffer>>();
async function loadResource(url: string) {
  assert(url.startsWith('local://'));
  if (!files.has(url)) {
    // The fixture has a 1x sprite only. Reuse it at all ratios and
    // match bench.ts for the two missing font stacks.
    const path = decodeURIComponent(url.slice(8)).replace(/(bright|basic)-v9@2x/, '$1-v9').replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//,
      'glyphs/Open Sans Semibold,Arial Unicode MS Bold/');
    files.set(url, Uint8Array.from(readFileSync(new URL(path, assets))));
  }
  return files.get(url)!;
}

function median(values: number[]) {
  const sorted = values.toSorted((a, b) => a - b);
  return (sorted[Math.floor((sorted.length - 1) / 2)] + sorted[Math.floor(sorted.length / 2)]) / 2;
}

function memoryMiB(renderer: MapRenderer) {
  const { memory } = (renderer as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm;
  return memory.buffer.byteLength / 2 ** 20;
}

async function compare(target: Tile | View, format: 'png' | 'webp' | { jpeg: number }) {
  // Separate shared instances so one path's high-water mark cannot hide the other's.
  function runner(direct: boolean) {
    const wasm = new WebAssembly.Module(binary);
    return async () => {
      const start = process.threadCpuUsage();
      const r = await MapRenderer.init(style, { wasm, loadResource, cache: { ttlMs: 0 } });
      let file: Uint8Array;
      const init = process.threadCpuUsage(start);
      let drawn = init;
      if (direct) file = await r.renderEncoded(target, format);
      else {
        const image = await ('z' in target ? r.renderTile(target) : r.renderView(target));
        drawn = process.threadCpuUsage(start);
        file = await (format === 'png' ? image.toPng() : format === 'webp' ? image.toWebp() : image.toJpeg(format.jpeg));
      }
      const { user, system } = process.threadCpuUsage(start);
      const mib = memoryMiB(r);
      r.dispose();
      const ms = (user + system) / 1000;
      const initMs = (init.user + init.system) / 1000;
      const drawMs = (drawn.user + drawn.system) / 1000 - initMs;
      return { file, ms, initMs, drawMs, encodeMs: ms - initMs - drawMs, mib };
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
  const dpr = target.pixelRatio ?? 1;
  const size = 'z' in target ? (target.tileSize ?? 512) * dpr : `${target.width * dpr}×${target.height * dpr}`;
  console.log(size, format, 'init/draw/encode', [init, draw, encode].map(v => median(v).toFixed(2)).join('/'),
    'ms, total', [median(before), median(after)].map(n => n.toFixed(2)).join(' → '),
    'ms, paired', (100 * delta).toFixed(1) + '%, faster', after.filter((t, i) => t < before[i]).length + '/' + pairs, 'Wasm MiB', memory);
}

// Centers over the four Berlin tiles. Keep the preview inside their footprint.
function preview(x: number, y: number): View {
  const lng = x / 2 ** 14 * 360 - 180;
  const lat = Math.atan(Math.sinh(Math.PI * (1 - 2 * y / 2 ** 14))) * 180 / Math.PI;
  return { center: [lng, lat], zoom: 14, width: 600, height: 315, pixelRatio: 2 };
}

async function series() {
  const basic = streets('basic');
  const views = Array.from({ length: 50 }, (_, i) => preview(8803 + (i % 10 - 4.5) / 15, 5375 + (Math.floor(i / 10) - 2) / 6));
  const inputs = views.flatMap(view => [style, basic].map(doc => ({ view, doc })));
  const reference: Uint8Array[] = [];
  async function batch(reuse: boolean) {
    // A new module object gives each batch a fresh instance even with zero TTL.
    const wasm = new WebAssembly.Module(binary);
    const shared = reuse ? createCache() : undefined;
    const times: number[] = [];
    let mib = 0;
    try {
      for (const [i, { view, doc }] of inputs.entries()) {
        const start = process.threadCpuUsage();
        const r = await MapRenderer.init(doc, { wasm, loadResource, cache: { ttlMs: 0, shared } });
        try {
          const file = await r.renderEncoded(view, 'png');
          const { user, system } = process.threadCpuUsage(start);
          times.push((user + system) / 1000);
          mib = Math.max(mib, memoryMiB(r));
          if (reference[i]) assert.deepEqual(file, reference[i]);
          else reference.push(file);
        } finally {
          r.dispose();
        }
      }
    } finally {
      shared?.dispose();
    }
    const p95 = times.toSorted((a, b) => a - b)[Math.ceil(times.length * .95) - 1];
    return { first: times[0], total: times.reduce((a, b) => a + b), p95, mib };
  }

  await batch(false); // Load all input bytes and collect expected files before timing.
  for (let i = 0; i < pairs; i++) {
    const first = await batch(i % 2 === 0);
    const second = await batch(i % 2 !== 0);
    const [plain, shared] = i % 2 ? [first, second] : [second, first];
    console.log(JSON.stringify({ plain, shared }));
  }
}

if (runSeries) {
  await series();
} else {
  const formats = ['png', 'webp', { jpeg: 85 }] as const;
  for (const pixelRatio of [1, 2, 4]) {
    for (const format of formats) await compare({ z: 14, x: 8803, y: 5375, tileSize: 512, pixelRatio }, format);
  }
  for (const format of formats) await compare(preview(8803, 5375), format);
}
