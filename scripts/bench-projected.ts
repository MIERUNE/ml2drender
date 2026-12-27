// Compare a baseline checkout with this one. See docs/measurements/projected-views.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setImmediate } from 'node:timers/promises';
import { MapRenderer } from '../packages/ml2drender/src/index.ts';

const [, , base, count = '21'] = process.argv;
const pairs = Number(count);
assert(base && Number.isSafeInteger(pairs) && pairs > 0);
const before: typeof MapRenderer = (await import(resolve(base, 'packages/ml2drender/src/index.ts'))).MapRenderer;
const modules = [base, '.'].map(dir => new WebAssembly.Module(readFileSync(
  resolve(dir, 'target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'))));
const assets = 'fixtures/render/assets/';
const style = JSON.parse(readFileSync(assets + 'styles/bright-v9.json', 'utf8'));
style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };
const presets: { label: string; projjson: object }[] = JSON.parse(readFileSync('examples/browser/src/projjson-presets.json', 'utf8'));
const files = new Map<string, Uint8Array<ArrayBuffer>>();
async function loadResource(url: string) {
  assert(url.startsWith('local://'));
  const path = decodeURIComponent(url.slice(8)).replace(/Open Sans (Regular|Italic),Arial Unicode MS Regular/,
    'Open Sans Semibold,Arial Unicode MS Bold');
  if (!files.has(path)) files.set(path, readFileSync(assets + path));
  await setImmediate(); // Let other views take the camera during the fetch.
  return files.get(path)!;
}

const lng = 8803 / 16384 * 360 - 180;
const lat = Math.atan(Math.sinh(Math.PI * (1 - 5375 / 8192))) * 180 / Math.PI;
const median = (xs: number[]) => xs.toSorted((a, b) => a - b)[xs.length >> 1];
const memory = (r: MapRenderer) => (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } })
  .backend.wasm.memory.buffer.byteLength / 2 ** 20;

async function compare(code: number, size: number, tiles: 'lru' | 'none', views = 1) {
  const instances = await Promise.all([before, MapRenderer].map((Ctor, i) =>
    Ctor.init(style, { wasm: modules[i], loadResource, cache: { tiles } })));
  const cameras = instances.map(r => code ? r.projected({
    projjson: presets.find(p => p.label.includes('EPSG:' + code))!.projjson,
    tileMatrixSet: { origin: [-2e7, 2e7], extentAtZoom0: 2 * Math.PI * 6378137 },
  }) : r);
  const times: number[][] = [[], []];
  const changes: number[] = [];
  try {
    for (let j = -6; j < pairs; j++) {
      const input = Array.from({ length: views }, (_, i) => ({
        center: [lng + ((j & 1) * views + i) * 0.00013, lat] as [number, number], zoom: 15, width: size, height: size,
      }));
      const draw = async (k: number) => {
        const start = performance.now();
        const images = await Promise.all(input.map(v => cameras[k].renderView(v)));
        if (j >= 0) times[k].push(performance.now() - start);
        return images.map(img => img.data);
      };
      assert.deepEqual(await draw(j & 1), await draw(1 - (j & 1)));
      if (j >= 0) changes.push(100 * (times[1][j] / times[0][j] - 1));
    }
    console.log(code || 'web', size, tiles, views, ...times.map(t => median(t).toFixed(2)),
      median(changes).toFixed(1) + '%', ...instances.map(memory));
  } finally {
    instances.forEach(r => r.dispose());
  }
}

console.log('CRS size tiles views base_ms head_ms paired base_MiB head_MiB');
for (const code of [0, 3857, 3035, 3034, 8857]) {
  for (const size of [512, 1024]) await compare(code, size, 'lru');
  await compare(code, 1024, 'none');
}
await compare(3035, 1024, 'none', 4);

// Separate public coordinate calls from rendering. Both directions share the same CRS.
const instances = await Promise.all([before, MapRenderer].map((Ctor, i) => Ctor.init(style, { wasm: modules[i], loadResource })));
try {
  const cameras = instances.map(r => r.projected({ projjson: presets.find(p => p.label.includes('EPSG:3035'))!.projjson }));
  const points = Array.from({ length: 1000 }, (_, i): [number, number] => [lng + i / 1e4, lat + i / 1e6]);
  for (const method of ['project', 'unproject'] as const) {
    const input = method === 'project' ? points : points.map(p => cameras[0].project(p)!);
    const times: number[][] = [[], []];
    for (let j = -6; j < pairs; j++) {
      const run = (k: number) => {
        const start = performance.now();
        const output = input.map(p => cameras[k][method](p));
        if (j >= 0) times[k].push(performance.now() - start);
        return output;
      };
      assert.deepEqual(run(j & 1), run(1 - (j & 1)));
    }
    console.log(method, input.length, ...times.map(t => median(t).toFixed(3)));
  }
} finally {
  instances.forEach(r => r.dispose());
}
