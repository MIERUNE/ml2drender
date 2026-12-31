// Local OpenFreeMap snapshot and usage in fill-multipolygons.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [root, base, trial, count = '15', order = '0'] = process.argv.slice(2);
const memoryOnly = count === 'memory';
const samples = memoryOnly ? 2 : Number(count);
assert(root && base && trial && Number.isInteger(samples) && samples > 0 && (memoryOnly || samples % 2));
assert(order === '0' || order === '1');
const tiles = [
  [14552, 6451], [14553, 6450], [14549, 6451], [14549, 6452],
  [14553, 6454], [14554, 6449], [14552, 6450], [14553, 6451],
];
const resources = new Map();
async function loadResource(url) {
  if (resources.has(url)) return resources.get(url);
  const u = decodeURIComponent(url);
  let path;
  if (/^local:\/\/tiles\/14-\d+-\d+\.mvt$/.test(u)) {
    path = u.slice(8);
  } else {
    const prefix = 'https://tiles.openfreemap.org/';
    assert(u.startsWith(prefix));
    const key = u.slice(prefix.length);
    assert(/^(fonts\/Noto Sans (Regular|Italic|Bold)\/\d+-\d+\.pbf|sprites\/ofm_f384\/ofm(@2x)?\.(json|png))$/.test(key));
    path = join('cache', key.replaceAll('/', '_'));
  }
  const bytes = Uint8Array.from(readFileSync(join(root, path)));
  resources.set(url, bytes);
  return bytes;
}

function now() {
  const { user, system } = process.threadCpuUsage();
  return (user + system) / 1000;
}

async function draw(style, wasm, [x, y], pixelRatio) {
  const start = now();
  const renderer = await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 }, loadResource });
  try {
    const { data } = await renderer.renderTile({ z: 14, x, y, tileSize: 512, pixelRatio });
    const ms = now() - start;
    const memory = renderer.backend.wasm.memory.buffer.byteLength / 1048576;
    return { data, ms, memory };
  } finally {
    renderer.dispose();
  }
}

const median = (xs) => xs.toSorted((a, b) => a - b)[xs.length >> 1];
async function measure(style, kind, dpr, start) {
  const modules = [base, trial].map((file) => new WebAssembly.Module(readFileSync(file)));
  const rows = [];
  const peaks = [0, 0];
  for (let j = memoryOnly ? 0 : -2; j < samples; j++) {
    const sums = [0, 0];
    for (let k = 0; k < tiles.length; k++) {
      const tile = tiles[(start + k + Math.max(0, j)) % tiles.length];
      const outputs = [];
      const first = (j + k + Number(order)) & 1;
      for (const i of [first, 1 - first]) {
        const { ms, data, memory } = await draw(style, modules[i], tile, dpr);
        sums[i] += ms;
        peaks[i] = Math.max(peaks[i], memory);
        outputs[i] = Buffer.from(data.buffer, data.byteOffset, data.byteLength);
      }
      assert(outputs[0].equals(outputs[1]), 'RGBA mismatch ' + tile);
    }
    if (j >= 0) rows.push(sums.map((s) => s / tiles.length));
  }
  if (memoryOnly) {
    console.log([kind, dpr, start, ...peaks].join(','));
    return;
  }
  const diffs = rows.map(([a, b]) => 100 * (b / a - 1));
  console.log([kind, dpr, samples, ...[0, 1].map((i) => median(rows.map((r) => r[i])).toFixed(3)),
    median(diffs).toFixed(2), diffs.filter((x) => x < 0).length, ...peaks].join(','));
}

console.log(memoryOnly ? 'case,dpr,start,base_MiB,trial_MiB' : 'case,dpr,pairs,base_ms,trial_ms,change_pct,wins,base_MiB,trial_MiB');
for (const kind of ['map', 'fill']) {
  const style = JSON.parse(readFileSync(join(root, 'bright.json'), 'utf8'));
  style.sources = {
    openmaptiles: { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 },
  };
  if (kind === 'fill') {
    style.layers = style.layers.filter((l) => ['background', 'fill'].includes(l.type));
    delete style.sprite;
    delete style.glyphs;
  }
  for (const dpr of [1, 2]) {
    for (let start = 0; start < (memoryOnly ? tiles.length : 1); start++) {
      await measure(style, kind, dpr, start);
    }
  }
}
