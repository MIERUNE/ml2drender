// Renderers share one WASM instance per module and memory limit. A renderer with ttlMs 0 frees its WASM renderer
// after each render, so serving many requests (e.g. a Cloudflare Workers isolate creating a
// renderer per request) reuses the same memory instead of growing it.
// Run: node tests/shared-instance.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { CompiledStyle, createMapSession, MapRenderer, type StyleSpecification } from '../src/index.ts';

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

{
  const renderer = await MapRenderer.init(style, { wasm });
  const flat = (await renderer.renderView(view)).data;
  assert.notDeepEqual((await renderer.renderView({ ...view, pitch: 85 })).data, flat);
  assert.deepEqual((await renderer.renderView(view)).data, flat);
  for (const pitch of [-1, 86, NaN, Infinity]) {
    await assert.rejects(renderer.renderView({ ...view, pitch }), /pitch/);
  }
}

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

// Memory belongs to the instance. Requests on the same page boundary can
// reuse the same memory, but a smaller limit must never inherit a larger heap.
{
  const blank = { version: 8 as const, sources: {}, layers: [] };
  const start = (memoryLimit?: number, ttlMs = 0) => MapRenderer.init(blank, { wasm, memoryLimit, cache: { ttlMs } });
  const [small, rounded, larger, dedicated] = await Promise.all([
    start(16 << 20), start((16 << 20) + 65535), start(96 << 20), start(16 << 20, Infinity),
  ]);
  assert.equal(memory(small), memory(rounded));
  assert.notEqual(memory(small), memory(larger));
  assert.notEqual(memory(small), memory(dedicated));
  assert.equal(memory(first), memory(await start(128 << 20)));
  const heap = memory(small);
  const remaining = ((16 << 20) - heap.buffer.byteLength) / 65536;
  assert.throws(() => heap.grow(remaining + 1), RangeError);
  const tiny = { ...view, width: 16, height: 16 };
  const original = await dedicated.renderView(tiny);
  await assert.rejects(dedicated.renderView({ ...view, width: 2048, height: 2048 }), /memory budget/);
  assert.deepEqual((await dedicated.renderView(tiny)).data, original.data);
  for (const bad of [0, -1, NaN, Infinity, (8 << 20) - 1, 2 ** 31 + 1, (16 << 20) + 0.5]) {
    await assert.rejects(start(bad), /memoryLimit/);
  }
  for (const bytes of [8 << 20, 2 ** 31]) {
    const map = await start(bytes);
    assert.equal((await map.renderView(tiny)).data.length, 1024);
    map.dispose();
  }
  const session = createMapSession({ wasm, memoryLimit: 16 << 20 });
  await session.submit({ style: blank, view: { ...view, width: 2048, height: 2048 } });
  await assert.rejects(session.render(), /memory budget/);
  await session.submit({ style: blank, view: tiny });
  assert.deepEqual((await session.render())?.image.data, original.data);
  session.dispose();
  for (const map of [small, rounded, larger, dedicated]) map.dispose();
}

// Observe actual handle lifetimes on an isolated module, including a trap
// during rendering. Restore the global API before leaving the test.
const module = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const instantiate = WebAssembly.instantiate;
const allocated: number[] = [];
const freed: number[] = [];
let trap = false;
let encodeTrap = false;
let directEncodes = 0;
let creationTrap = false;
let instances = 0;
const oldestTickets: number[] = [];
try {
  WebAssembly.instantiate = (async (m: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(m, imports);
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
      renderer_from_style(...args: number[]) {
        if (creationTrap) throw new WebAssembly.RuntimeError('simulated creation trap');
        return api.renderer_from_style(...args);
      },
      renderer_render(...args: number[]) {
        if (trap) throw new WebAssembly.RuntimeError('simulated render trap');
        oldestTickets.push(args[1]!);
        return api.renderer_render(...args);
      },
      encode_png(...args: number[]) {
        if (args[0] === api.out_ptr() && args[1] === api.out_len()) directEncodes++;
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
  const editable = await red.renderView(small);
  const png = await red.renderEncoded(small, 'png');
  assert.equal(directEncodes, 1, 'encode directly from the Wasm output before releasing it');
  assert.deepEqual(png, await editable.toPng());
  editable.data.fill(0);
  assert.notDeepEqual(png, await editable.toPng(), 'the editable path still reads caller changes');
  const image = await red.renderView(small);
  const draw = async (color: string) => (await MapRenderer.init(background(color), shared)).renderView(small);
  assert.deepEqual((await draw('red')).data, image.data);
  assert.deepEqual(allocated, [1], 'identical JSON shares the compiled style');
  assert.notDeepEqual((await draw('blue')).data, image.data);
  const firstBlue = allocated.at(-1)!;
  await draw('green');
  await draw('yellow');
  await red.renderView(small);
  await draw('black');
  assert.deepEqual(freed, [firstBlue], 'hit refreshes the LRU order');
  await draw('blue');
  assert.equal(allocated.length, 6, 'evicted styles recompile');
  assert.equal(new Set(allocated).size, 6, 'compiled style handles are never recycled');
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

  // Pad the key without building thousands of real layers. Two of these
  // snapshots fit together, but a third exceeds the byte budget before the
  // four-entry limit. A hit must still refresh the eviction order.
  const large = async (color: string, mib = 2) => {
    const r = await MapRenderer.init({ ...background(color), name: 'x'.repeat(mib * 1024 * 1024) }, shared);
    const result = await r.renderView(small);
    r.dispose();
    return result.data;
  };
  const start = allocated.length;
  assert.deepEqual(await large('red'), image.data);
  await large('blue');
  const blue = allocated.at(-1)!;
  await large('red');
  assert.equal(allocated.length, start + 2);
  await large('green');
  assert.ok(freed.includes(blue), 'byte pressure evicts the least recently used handle');
  await large('red');
  assert.equal(allocated.length, start + 3);

  // A single oversized style can render, but owns only a temporary handle.
  for (let i = 0; i < 2; i++) {
    assert.deepEqual(await large('red', 6), image.data);
    assert.equal(freed.at(-1), allocated.at(-1));
  }
  await large('red');
  assert.equal(allocated.length, start + 5, 'oversized styles bypass the cache without displacing hot entries');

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

  const freeCount = freed.length;
  creationTrap = true;
  await assert.rejects(large('red', 6), /simulated creation trap/);
  creationTrap = false;
  assert.equal(freed.length, freeCount, 'a trapped allocator must not free temporary handles');
  assert.deepEqual((await draw('red')).data, image.data);
  assert.equal(instances, 4);

  const direct = await MapRenderer.init(background('red'), shared);
  encodeTrap = true;
  await assert.rejects(direct.renderEncoded(small, 'png'), WebAssembly.RuntimeError);
  encodeTrap = false;
  await assert.rejects(direct.renderView(small), /crashed/);
  assert.deepEqual((await draw('red')).data, image.data);
  assert.equal(instances, 5, 'a trap after releasing a zero-TTL renderer retires the instance');

  // Only the instance that trapped should be replaced.
  const limited = { ...shared, memoryLimit: 16 << 20 };
  const other = await MapRenderer.init(background('red'), limited);
  trap = true;
  await assert.rejects(other.renderView(small), WebAssembly.RuntimeError);
  trap = false;
  assert.deepEqual((await draw('red')).data, image.data);
  assert.equal(instances, 6, 'the default limit still uses its previous instance');
  const fresh = await MapRenderer.init(background('red'), limited);
  assert.notEqual(memory(fresh), memory(other));
  assert.deepEqual((await fresh.renderView(small)).data, image.data);
  assert.equal(instances, 7);

  {
    // A slow draw protects the other tiles of its core. When the TTL replaces
    // that core, its pending ticket must not pin the next core's cache.
    let now = 0;
    const started = Promise.withResolvers<void>();
    const delayed = Promise.withResolvers<null>();
    const map = await MapRenderer.init({
      version: 8, sources: { v: { type: 'vector', tiles: ['tile/{z}/{x}/{y}'] } },
      layers: [{ id: 'f', type: 'fill', source: 'v', 'source-layer': 'a' }],
    }, {
      wasm: module, cache: { ttlMs: 100, clock: () => now },
      loadResource: async url => {
        if (url === 'tile/2/0/1') {
          started.resolve();
          return delayed.promise;
        }
        return null;
      },
    });
    const tile = (x: number) => map.renderTile({ z: 2, x, y: 1, tileSize: 512 });
    oldestTickets.length = 0;
    const slow = tile(0);
    await started.promise;
    await tile(1);
    now = 101;
    await tile(2);
    await tile(3);
    delayed.resolve(null);
    await slow;
    map.dispose();
    assert.deepEqual(oldestTickets, [1, 3, 4, 1]);
  }

  // First-class CompiledStyle compiles once into the shared Wasm instance and reuses its handle
  // across zero-TTL renderers without recompiling or evicting from the bounded cache.
  {
    const beforeAlloc = allocated.length;
    const beforeFree = freed.length;
    const filtered: StyleSpecification = {
      version: 8,
      sources: { g: { type: 'geojson', data: { type: 'FeatureCollection', features: [
        { type: 'Feature', properties: { keep: 1 }, geometry: { type: 'Point', coordinates: [0, 0] } },
        { type: 'Feature', properties: { keep: 0 }, geometry: { type: 'Point', coordinates: [0, 0] } },
      ] } } },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
        { id: 'pt', type: 'circle', source: 'g', paint: { 'circle-color': '#ff0000', 'circle-radius': 10 } },
      ],
    };
    const compiled = await CompiledStyle.compile(filtered, {
      wasm: module,
      sourceFilters: { g: ['==', ['get', 'keep'], 1] },
    });
    assert.equal(allocated.length, beforeAlloc + 1, 'CompiledStyle.compile allocates one handle');
    const handle = allocated.at(-1)!;
    // Inherits wasm and memoryLimit from CompiledStyle when omitted.
    const r1 = await MapRenderer.init(compiled, { cache: { ttlMs: 0 } });
    const r2 = await MapRenderer.init(compiled, { cache: { ttlMs: 0 } });
    const r3 = await MapRenderer.init(compiled); // positive TTL uses a dedicated Wasm instance
    const dotView = { center: [0, 0] as [number, number], zoom: 0, width: 16, height: 16 };
    const [img1, img2, img3] = await Promise.all([r1.renderView(dotView), r2.renderView(dotView), r3.renderView(dotView)]);
    assert.deepEqual(img1.data, img2.data);
    assert.deepEqual(img1.data, img3.data);
    assert.deepEqual([...img1.data.subarray((8 * 16 + 8) * 4, (8 * 16 + 8) * 4 + 4)], [255, 0, 0, 255]);
    assert.equal(allocated.length, beforeAlloc + 2, 'zero-TTL renderers reuse handle; dedicated instance compiles once');
    assert.equal(freed.length, beforeFree + 1, 'dedicated instance frees its temporary handle, keeping compiled handle live');
    // Option mismatches and duplicate sourceFilters reject cleanly.
    await assert.rejects(MapRenderer.init(compiled, { sourceFilters: { g: true } }), TypeError);
    await assert.rejects(MapRenderer.init(compiled, { wasm }), TypeError);
    await assert.rejects(MapRenderer.init(compiled, { memoryLimit: 64 << 20 }), RangeError);
    // Disposing CompiledStyle frees its handle once and rejects new cores, while a live positive-TTL core keeps rendering.
    compiled.dispose();
    compiled[Symbol.dispose]();
    assert.equal(freed.length, beforeFree + 2);
    assert.equal(freed.at(-1), handle);
    await assert.rejects(MapRenderer.init(compiled), /disposed/);
    await assert.rejects(r1.renderView(dotView), /disposed/);
    assert.deepEqual((await r3.renderView(dotView)).data, img1.data);
    r1.dispose();
    r2.dispose();
    r3.dispose();
  }
} finally {
  WebAssembly.instantiate = instantiate;
}
console.log('ok: shared style handles, eviction, opt-out and recovery');

// A draw waiting for one tile keeps the tiles it has, including one shared with a draw that
// finished since, but not those of every later draw.
{
  const stalled = Promise.withResolvers<null>();
  const loads = new Map<string, number>();
  const map = await MapRenderer.init({
    version: 8, sources: { v: { type: 'vector', tiles: ['{z}/{x}/{y}'] } },
    layers: [{ id: 'f', type: 'fill', source: 'v', 'source-layer': 'a' }],
  }, {
    wasm: module, cache: { ttlMs: Infinity },
    loadResource: async url => {
      loads.set(url, (loads.get(url) ?? 0) + 1);
      return url === '3/1/3' ? stalled.promise : null;
    },
  });
  const tile = (x: number, y: number) => map.renderTile({ z: 3, x, y, tileSize: 512 });
  const slow = map.renderView({ center: [-135, 21.9], zoom: 3, width: 500, height: 300 });
  await tile(0, 3);
  for (let i = 0; i < 24; i++) await tile(2 + i % 6, Math.floor(i / 6));
  await tile(2, 0);
  assert.equal(loads.get('3/2/0'), 2, 'the tiles of finished draws are evicted while one waits');
  stalled.resolve(null);
  await slow;
  assert.equal(loads.get('3/0/3'), 1, 'the waiting draw kept its own tile');
  map.dispose();
}

// A renderer waiting for its next resource must not hold an output that the
// others could draw into. Each 512 px tile at 2x needs 4 MiB.
{
  const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  const start = async () => {
    const steps = ['source.json', 'tile/0/0/0'].map(url => ({
      url, asked: Promise.withResolvers<void>(), reply: Promise.withResolvers<Uint8Array | null>(),
    }));
    const r = await MapRenderer.init({
      version: 8, sources: { v: { type: 'vector', url: 'source.json' } },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': 'red' } },
        { id: 'f', type: 'fill', source: 'v', 'source-layer': 'a' },
      ],
    }, { wasm, cache: { ttlMs: 0 }, loadResource: url => {
      const step = steps.find(s => s.url === url)!;
      step.asked.resolve();
      return step.reply.promise;
    } });
    const image = r.renderTile({ z: 0, x: 0, y: 0, tileSize: 512, pixelRatio: 2 });
    await steps[0]!.asked.promise;
    return {
      size: () => memory(r).buffer.byteLength,
      source: async () => {
        steps[0]!.reply.resolve(new TextEncoder().encode('{"tiles":["tile/{z}/{x}/{y}"],"maxzoom":0}'));
        await steps[1]!.asked.promise;
      },
      tile: async () => { steps[1]!.reply.resolve(null); return (await image).data; },
    };
  };
  const draws = [];
  for (let i = 0; i < 4; i++) draws.push(await start());
  await draws[0]!.source();
  const reference = await draws[0]!.tile();
  const size = draws[0]!.size();
  // The rest now wait for tiles together, then draw one after another.
  for (const draw of draws.slice(1)) await draw.source();
  for (const draw of draws.slice(1).reverse()) assert.deepEqual(await draw.tile(), reference);
  assert.equal(draws[0]!.size(), size, 'waiting renderers hold no output');
  console.log(`ok: 4 overlapping 2x tiles in ${(size / 2 ** 20).toFixed(1)} MiB of WASM memory`);
}
