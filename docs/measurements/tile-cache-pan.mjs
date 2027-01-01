// Run on the local responses from gl-js-experience. See tile-cache-budget.md.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const { values, positionals: [directory, ...binaries] } = parseArgs({
  allowPositionals: true,
  options: {
    runs: { type: 'string', default: '5' },
    copies: { type: 'string', default: '1' },
    hold: { type: 'string', default: '0,11' },
  },
});
const repetitions = Number(values.runs), copies = Number(values.copies);
assert.ok(directory && binaries.length && [copies, repetitions].every(n => Number.isSafeInteger(n) && n > 0),
  'node tile-cache-pan.mjs <recordings> <wasm> [other.wasm ...] [--runs 5] [--copies 1] [--hold 0,11]');

function recorded(url) {
  const file = join(directory, createHash('sha256').update(url).digest('hex').slice(0, 24));
  const metadata = JSON.parse(readFileSync(file + '.json'));
  assert.equal(metadata.url, url);
  assert.equal(metadata.status, 200);
  return readFileSync(file);
}

// Only the vector geometry. A single, known request can then hold the first render open.
const liberty = JSON.parse(recorded('https://tiles.openfreemap.org/styles/liberty'));
const planet = JSON.parse(recorded(liberty.sources.openmaptiles.url));
const style = {
  version: 8,
  sources: { openmaptiles: { type: 'vector', tiles: ['local://{z}/{x}/{y}'], maxzoom: 14 } },
  layers: liberty.layers.filter(layer => layer.source === 'openmaptiles' &&
    ['fill', 'line', 'circle'].includes(layer.type) && !layer.paint?.[layer.type + '-pattern']),
};
// Independent source caches read identical tiles. The host still loads each URL just once per miss.
const layers = style.layers.slice();
for (let i = 1; i < copies; ++i) {
  const source = 'copy' + i;
  style.sources[source] = style.sources.openmaptiles;
  for (const layer of layers) style.layers.push({ ...layer, source, id: i + '-' + layer.id });
}
const tiles = new Map();
const views = [];
for (const [row, y] of [6450, 6451, 6452].entries()) {
  for (const x of row % 2 ? [14554, 14553, 14552, 14551] : [14551, 14552, 14553, 14554]) {
    const url = planet.tiles[0].replace('{z}', '14').replace('{x}', String(x)).replace('{y}', String(y));
    tiles.set(`local://14/${x}/${y}`, recorded(url));
    views.push({ z: 15, x: 2 * x, y: 2 * y, tileSize: 512 });
  }
}
const urls = [...tiles.keys()];
const holds = values.hold.split(',').map(Number);
assert.ok(holds.every(n => Number.isSafeInteger(n) && n >= 0 && n < views.length),
  'Hold the first response for 0 to 11 subsequent draws');
const modules = binaries.map(file => new WebAssembly.Module(readFileSync(file)));
const reference = [];
for (const view of views) {
  const r = await MapRenderer.init(style, { wasm: modules[0], loadResource: async url => tiles.get(url) });
  try {
    const { data } = await r.renderTile(view);
    assert.ok(data.some(channel => channel > 0));
    reference.push(Buffer.from(data));
  } finally {
    r.dispose();
  }
}

async function replay(wasm, hold) {
  const requested = Promise.withResolvers(), resume = Promise.withResolvers();
  const loads = [];
  const r = await MapRenderer.init(style, {
    wasm, cache: { ttlMs: Infinity },
    async loadResource(url) {
      assert.ok(tiles.has(url), url);
      loads.push(url);
      if (loads.length === 1 && hold > 0) {
        requested.resolve();
        await resume.promise;
      }
      return tiles.get(url);
    },
  });
  // The live Wasm instance is internal to this version of MapRenderer.
  const pages = () => r.backend.wasm.memory.buffer.byteLength / 65536;
  const times = [];
  async function draw(i, measure = true) {
    const start = performance.now();
    const { data } = await r.renderTile(views[i]);
    if (measure) times.push(performance.now() - start);
    assert.ok(reference[i].equals(new Uint8Array(data.buffer, data.byteOffset, data.byteLength)), `pixels differ for ${urls[i]}`);
  }
  try {
    // Exclude the first draw from latency in all cases because it can be delayed deliberately.
    const first = draw(0, false);
    if (hold > 0) await Promise.race([requested.promise, first]);
    else await first;
    for (let i = 1; i <= hold; ++i) await draw(i);
    const beforeRelease = pages();
    resume.resolve();
    await first;
    const afterRelease = pages();
    for (let i = hold + 1; i < views.length; ++i) await draw(i);
    assert.deepEqual(loads, urls);
    for (let i = views.length - 1; i >= 0; --i) await draw(i);
    times.sort((a, b) => a - b);
    return { beforeRelease, afterRelease, peak: pages(), reloads: loads.slice(views.length).map(url => urls.indexOf(url)),
      p95: times[Math.ceil(times.length * 0.95) - 1] };
  } finally {
    resume.resolve();
    r.dispose();
  }
}

const cases = modules.flatMap((wasm, i) => holds.map(hold => ({ wasm, i, hold })));
for (let run = 0; run < repetitions; run++) {
  for (const { wasm, i, hold } of run % 2 ? cases.toReversed() : cases) {
    const result = await replay(wasm, hold);
    console.log(JSON.stringify({ binary: binaries[i], copies, run, hold, ...result }));
  }
}
