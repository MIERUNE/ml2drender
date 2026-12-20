// Renderers share one WASM instance per module. A renderer with ttlMs 0 frees its WASM renderer
// after each render, so serving many requests (e.g. a Cloudflare Workers isolate creating a
// renderer per request) reuses the same memory instead of growing it.
// Run: node tests/shared-instance.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const features = Array.from({ length: 2000 }, (_, i) => {
  const [x, y] = [(i % 50) * 0.02, Math.floor(i / 50) * 0.02];
  return { type: 'Feature' as const, properties: { k: i % 3 }, geometry: { type: 'Polygon' as const, coordinates: [[[x, y], [x + 0.015, y], [x + 0.01, y + 0.015], [x, y]]] } };
});
const style: StyleSpecification = {
  version: 8,
  sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
  layers: [
    { id: 'f', type: 'fill', source: 'g', paint: { 'fill-color': ['match', ['get', 'k'], 0, '#c33', 1, '#3c3', '#33c'] } },
    { id: 'l', type: 'line', source: 'g', paint: { 'line-width': 2 } },
  ],
};
const view = { center: [0.5, 0.4] as [number, number], zoom: 9, width: 512, height: 512 };
const memory = (r: MapRenderer) => (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm.memory;

const first = await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 } });
const expected = (await first.renderView(view)).data;
// The first render can peak lower than the ones after it (8.1 vs 8.8 MiB here since deferred fill
// triangulation), so take the size once a few renders have run, then require it to hold.
for (let i = 0; i < 3; i++) {
  await (await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 } })).renderView(view);
}
const size = memory(first).buffer.byteLength;
for (let i = 0; i < 20; i++) {
  const r = await MapRenderer.init(style, { wasm, cache: { ttlMs: 0 } });
  assert.equal(memory(r), memory(first), 'renderers of one module share an instance');
  assert.deepEqual((await r.renderView(view)).data, expected);
}
assert.equal(memory(first).buffer.byteLength, size, 'repeated renders reuse the freed memory');
console.log(`ok: 24 renders in ${(size / 2 ** 20).toFixed(1)} MiB of WASM memory`);


// A new renderer can reuse the compiled GeoJSON index while starting with fresh resources.
const options = { wasm, cache: { ttlMs: 0, reuseStyle: true } };
const compiled = await MapRenderer.init(style, options);
assert.equal(memory(compiled), memory(first));
assert.deepEqual((await compiled.renderView(view)).data, expected);
assert.deepEqual((await (await MapRenderer.init(style, options)).renderView(view)).data, expected);

// Observe actual handle lifetimes on an isolated module, including a trap
// during rendering. Restore the global API before leaving the test.
const module = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const instantiate = WebAssembly.instantiate;
const allocated: number[] = [];
const freed: number[] = [];
let trap = false;
let encodeTrap = false;
let instances = 0;
try {
  WebAssembly.instantiate = (async (m: WebAssembly.Module) => {
    const { exports } = await instantiate(m);
    instances++;
    const api = exports as Record<string, (...args: number[]) => number>;
    return { exports: {
      ...exports,
      style_compile(...args: number[]) {
        const handle = api.style_compile(...args);
        allocated.push(handle);
        return handle;
      },
      style_free(handle: number) {
        freed.push(handle);
        api.style_free(handle);
        assert.equal(api.renderer_from_style(handle, 0, 0, 0, 0, 8, 8, 1, 0, 0), 0);
      },
      renderer_render(...args: number[]) {
        if (trap) throw new WebAssembly.RuntimeError('simulated render trap');
        return api.renderer_render(...args);
      },
      encode_png(...args: number[]) {
        if (encodeTrap) throw new WebAssembly.RuntimeError('simulated encode trap');
        return api.encode_png(...args);
      },
    } };
  }) as unknown as typeof WebAssembly.instantiate;

  const background = (color: string): StyleSpecification => ({
    version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }],
  });
  const shared = { wasm: module, cache: { ttlMs: 0, reuseStyle: true } };
  const small = { ...view, width: 8, height: 8 };
  const red = await MapRenderer.init(background('red'), shared);
  const image = await red.renderView(small);
  const draw = async (color: string) => (await MapRenderer.init(background(color), shared)).renderView(small);
  assert.deepEqual((await draw('red')).data, image.data);
  assert.deepEqual(allocated, [1], 'identical JSON shares the compiled style');
  assert.notDeepEqual((await draw('blue')).data, image.data);
  await draw('green');
  await draw('yellow');
  await red.renderView(small);
  await draw('black');
  assert.deepEqual(freed, [2], 'hit refreshes the LRU order');
  await draw('blue');
  assert.deepEqual(allocated, [1, 2, 3, 4, 5, 6], 'evicted styles recompile');
  const optOut = await MapRenderer.init(background('white'), { wasm: module, cache: { ttlMs: 0, reuseStyle: false } });
  await optOut.renderView(small);
  assert.equal(allocated.length, 6);

  const started = Promise.withResolvers<void>();
  const reply = Promise.withResolvers<null>();
  const remote = await MapRenderer.init({
    version: 8, sources: { v: { type: 'vector', tiles: ['tile/{z}/{x}/{y}'] } },
    layers: [...background('red').layers, { id: 'f', type: 'fill', source: 'v', 'source-layer': 'a' }],
  }, { ...shared, loadResource: async () => { started.resolve(); return reply.promise; } });
  const pending = remote.renderView(small);
  await started.promise;
  const active = allocated.at(-1)!;
  for (const color of ['white', 'yellow', 'green', 'purple']) await draw(color);
  assert.ok(freed.includes(active), 'the style was freed while its renderer awaited a tile');
  reply.resolve(null);
  assert.deepEqual((await pending).data, image.data);

  const uncached = await MapRenderer.init(background('purple'), { wasm: module, cache: { ttlMs: 0 } });
  const before = allocated.length;
  await uncached.renderView(small);
  assert.equal(allocated.length, before, 'reuse is opt-in');

  trap = true;
  await assert.rejects(red.renderView(small), WebAssembly.RuntimeError);
  trap = false;
  await assert.rejects(red.renderView(small), /crashed/);
  assert.deepEqual((await draw('red')).data, image.data);
  assert.equal(instances, 2, 'the replacement is shared');
  assert.equal(allocated.at(-1), 1, 'the replacement starts with a new handle table');

  // A trap during image encoding also retires the poisoned WASM instance.
  const enc = await MapRenderer.init(background('red'), shared);
  const rendered = await enc.renderView(small);
  encodeTrap = true;
  await assert.rejects(rendered.toPng(), WebAssembly.RuntimeError);
  encodeTrap = false;
  await assert.rejects(rendered.toPng(), /crashed/);
  await assert.rejects(enc.renderView(small), /crashed/);
  assert.deepEqual((await draw('red')).data, image.data);
  assert.equal(instances, 3, 'encoding trap triggers a clean replacement instance');
} finally {
  WebAssembly.instantiate = instantiate;
}
console.log('ok: shared style handles, eviction, opt-out and recovery');
