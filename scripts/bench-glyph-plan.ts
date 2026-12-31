// After pnpm fixtures and building both revisions, run:
// node scripts/bench-glyph-plan.ts base.wasm candidate.wasm
// Pan by one pixel over already decoded Berlin tiles, before any glyphs arrive.
// Time set_view + needs, excluding loading, placement and drawing.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import type {ViewArgs, WasmExports} from '../packages/ml2drender/src/wasm-bridge.ts';
import {createWasmMemory, outputText, withBytes, withText} from '../packages/ml2drender/src/wasm-memory.ts';
import {shift} from './bench-labels.ts';

const assets = new URL('../fixtures/render/assets/', import.meta.url);
const builds = process.argv.slice(2).map(path => {
  const module = new WebAssembly.Module(readFileSync(path));
  return new WebAssembly.Instance(module, { env: { memory: createWasmMemory(module) }, ml2drender: { word_starts: () => 0 } }).exports as unknown as WasmExports;
});
assert.equal(builds.length, 2, 'expected base.wasm and candidate.wasm');
const cpu = () => {
  const {user, system} = process.threadCpuUsage();
  return user + system;
};
const median = (values: number[]) => [...values].sort((a, b) => a - b)[values.length >> 1];

function prepare(w: WasmExports, style: string, tiles: number) {
  const x = tiles === 1 ? 8803.5 : 8803;
  const y = tiles === 1 ? 5375.5 : 5375;
  const center: [number, number] = [360 * x / 16384 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * y / 16384))) * 180 / Math.PI];
  const size = tiles === 1 ? 502 : 1010;
  const views: ViewArgs[] = [0, 1].map(dx => [...shift(center, 14, dx, 0), 14, 0, size, size, 1, 0, 0]);
  const r = withText(w, style, (ptr, len) => w.renderer_new(ptr, len, ...views[0]));
  assert.ok(r);
  let loaded = 0;
  for (let round = 0; ; round++) {
    w.renderer_needs(r);
    const urls = outputText(w).split('\n').filter(url => url && !url.startsWith('local://glyphs/'));
    if (!urls.length) break;
    assert.ok(round < 4, 'tile and sprite requests did not settle');
    for (const url of urls) {
      assert.match(url, /^local:\/\/(tiles|sprites)\/[\w.-]+$/);
      const bytes = readFileSync(new URL(url.slice(8), assets));
      if (url.endsWith('.mvt')) loaded++;
      withText(w, url, (p, n) => withBytes(w, bytes, (q, m) => w.renderer_provide(r, p, n, q, m, 1)));
    }
  }
  assert.equal(loaded, tiles);
  const scan = (view: ViewArgs) => {
    assert.notEqual(w.renderer_set_view(r, ...view), 0);
    return w.renderer_needs(r);
  };
  const requests = [views[1], views[0]].map(view => {
    assert.ok(scan(view) > 0);
    return outputText(w);
  });
  return {
    requests,
    free: () => w.renderer_free(r),
    sample() {
      const start = cpu();
      for (let i = 0; i < 16; i++) {
        scan(views[1]);
        scan(views[0]);
      }
      return (cpu() - start) / 32;
    },
  };
}

for (const name of ['basic-v9', 'bright-v9']) {
  const style = JSON.parse(readFileSync(new URL('styles/' + name + '.json', assets), 'utf8'));
  style.sources.maplibre = {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14};
  for (const tiles of [1, 4]) {
    const [a, b] = builds.map(w => prepare(w, JSON.stringify(style), tiles));
    assert.deepEqual(a.requests, b.requests);
    const base = [], candidate = [], changes = [];
    for (let i = -12; i < 81; i++) {
      const [first, second] = i % 2 ? [a.sample(), b.sample()] : [b.sample(), a.sample()];
      const [x, y] = i % 2 ? [first, second] : [second, first];
      if (i < 0) continue;
      base.push(x);
      candidate.push(y);
      changes.push(100 * (y / x - 1));
    }
    console.log(name, tiles, tiles === 1 ? 'tile' : 'tiles', median(base).toFixed(1), '→', median(candidate).toFixed(1), 'µs',
      median(changes).toFixed(1) + '%', changes.filter(d => d < 0).length + '/' + changes.length, 'faster');
    a.free();
    b.free();
  }
}
