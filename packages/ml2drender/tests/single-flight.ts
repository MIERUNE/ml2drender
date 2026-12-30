// Overlapping renders on one MapRenderer fetch each URL once.
// Run: node tests/single-flight.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const style = {
  version: 8 as const,
  sources: { v: { type: 'vector' as const, tiles: ['t/{z}/{x}/{y}'] } },
  layers: [{ id: 'f', type: 'fill' as const, source: 'v', 'source-layer': 'l' }],
};
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const calls = new Map<string, number>();
const renderer = await MapRenderer.init(style, {
  wasm,
  cache: { ttlMs: Infinity },
  loadResource: async (url) => {
    calls.set(url, (calls.get(url) ?? 0) + 1);
    // Per-URL latency, so one render still waits for some tiles while others are done.
    const [, , x, y] = url.split('/').map(Number);
    await sleep(5 + ((x * 7 + y * 13) % 20));
    return null;
  },
});

// Views around the z3 tile corners (1..3, 4): adjacent views share 2 of their 4 tiles, 8 tiles total.
await Promise.all([1, 2, 3, 2, 1, 3].map(async (x, i) => {
  await sleep(i * 4);
  await renderer.renderView({ center: [x * 45 - 180, 0], zoom: 3, width: 200, height: 200 });
}));

assert.ok(calls.size <= 8, `${calls.size} tiles exceed the WASM tile cache`);
assert.deepEqual([...calls].filter(([, n]) => n > 1), []);
console.log(`ok: ${calls.size} URLs fetched once each`);

// Many overlapping renders need far more tiles than the WASM tile cache keeps (8 per source): no
// render drops tiles another one has been given and not drawn yet, so each URL is fetched once.
const many = new Map<string, number>();
const busy = await MapRenderer.init(style, {
  wasm,
  cache: { ttlMs: Infinity },
  loadResource: async (url) => {
    many.set(url, (many.get(url) ?? 0) + 1);
    const [, , x, y] = url.split('/').map(Number);
    await sleep(5 + ((x * 7 + y * 13) % 40));
    return null;
  },
});
await Promise.all(Array.from({ length: 64 }, (_, i) => busy.renderTile({ z: 6, x: i % 8, y: Math.floor(i / 8), margin: 64 })));
assert.ok(many.size > 8, `${many.size} tiles fit the WASM tile cache`);
assert.deepEqual([...many].filter(([, n]) => n > 1), []);
console.log(`ok: ${many.size} URLs fetched once each by 64 overlapping renders`);

// A TileJSON source with a single empty vector layer. Two siblings share a parent at z1.
const remote = { ...style, sources: { v: { type: 'vector' as const, url: 'metadata' } } };
const metadata = new TextEncoder().encode(JSON.stringify({ tiles: ['t/{z}/{x}/{y}'], maxzoom: 1 }));
const tile = new Uint8Array([26, 5, 10, 1, 108, 120, 2]);
const child = (x: number) => ({ z: 2, x, y: 0, tileSize: 512 });
for (const tiles of ['none', 'parent', 'lru'] as const) {
  const urls: string[] = [];
  const r = await MapRenderer.init(remote, {
    wasm,
    cache: { tiles },
    loadResource: async url => {
      urls.push(url);
      return url === 'metadata' ? metadata : tile;
    },
  });
  await Promise.all([r.renderTile(child(0)), r.renderTile(child(1))]);
  assert.deepEqual(urls, ['metadata', 't/1/0/0']);
  await r.renderTile(child(1));
  await r.renderTile(child(2));
  await r.renderTile(child(0));
  assert.equal(urls.filter(u => u === 'metadata').length, 1);
  assert.equal(urls.filter(u => u === 't/1/0/0').length, { none: 3, parent: 2, lru: 1 }[tiles]);
  assert.equal(urls.filter(u => u === 't/1/1/0').length, 1);
}
let metadataCalls = 0;
const fresh = await MapRenderer.init(remote, {
  wasm,
  cache: { ttlMs: 0, tiles: 'parent' },
  loadResource: async url => {
    if (url !== 'metadata') return tile;
    metadataCalls++;
    return metadata;
  },
});
await fresh.renderTile(child(0));
await fresh.renderTile(child(1));
assert.equal(metadataCalls, 2);
const compiled = await MapRenderer.init(remote, {
  wasm,
  cache: { ttlMs: 0, reuseStyle: true },
  loadResource: async url => {
    if (url !== 'metadata') return tile;
    metadataCalls++;
    return metadata;
  },
});
await compiled.renderTile(child(0));
await compiled.renderTile(child(1));
assert.equal(metadataCalls, 4, 'a compiled style must not retain fetched TileJSON at zero TTL');
console.log('ok: tile retention, overlapping siblings and zero TTL');

// Interleave both sprite sheets on one core. Even an immediate loader yields
// to the next view between needs() and provide().
const camera = { center: [0, 0] as [number, number], zoom: 0, width: 32, height: 32 };
const patterned = {
  version: 8 as const, sources: {}, sprite: 'sheet',
  layers: [{ id: 'b', type: 'background' as const, paint: { 'background-pattern': 'dot' } }],
};
const sheets = new Map<string, Uint8Array>();
for (const [ratio, color] of [[1, 'red'], [2, 'blue']] as const) {
  const name = ratio === 1 ? 'sheet' : 'sheet@2x';
  const size = 4 * ratio;
  const solid = await MapRenderer.init({
    version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': color } }],
  }, { wasm });
  const image = await solid.renderView({ ...camera, width: size, height: size });
  sheets.set(name + '.png', await image.toPng());
  sheets.set(name + '.json', new TextEncoder().encode(JSON.stringify({
    dot: { x: 0, y: 0, width: size, height: size, pixelRatio: ratio },
  })));
  solid.dispose();
}
for (const cache of [{ tiles: 'lru' }, { tiles: 'none' }, { tiles: 'parent' }, { ttlMs: 0 }] as const) {
  const requests: string[] = [];
  const r = await MapRenderer.init(patterned, { wasm, cache, loadResource: async url => {
    requests.push(url);
    return sheets.get(url) ?? null;
  } });
  const ratios = [1, 2, 1, 1.5];
  const images = await Promise.all(ratios.map(pixelRatio => r.renderView({ ...camera, pixelRatio })));
  assert.deepEqual(requests.sort(), [...sheets.keys()].sort());
  for (const [i, image] of images.entries()) {
    assert.equal(image.width, camera.width * ratios[i]);
    assert.deepEqual([...image.data.slice(0, 4)], ratios[i] === 1 ? [255, 0, 0, 255] : [0, 0, 255, 255]);
  }
  r.dispose();
}
console.log('ok: concurrent views share one request per sprite URL across pixel ratios');

// Expiring a core must not retire the replacement when the old request completes.
let resume!: () => void;
let started!: () => void;
const slow = new Promise<void>(resolve => { resume = resolve; });
const loading = new Promise<void>(resolve => { started = resolve; });
let loads = 0;
let definitions = 0;
const expiring = await MapRenderer.init(remote, {
  wasm,
  cache: { ttlMs: 5, tiles: 'parent' },
  loadResource: async url => {
    if (url === 'metadata') {
      definitions++;
      return metadata;
    }
    if (++loads === 1) {
      started();
      await slow;
    }
    return tile;
  },
});
const pending = expiring.renderTile(child(0));
await loading;
await sleep(15);
await expiring.renderTile(child(2));
resume();
await pending;
assert.equal(loads, 2);
assert.equal(definitions, 2);

// Share a pending response across zero-TTL batches, including missing tiles.
for (const resource of [tile, null]) {
  let requests = 0;
  const uncached = await MapRenderer.init(style, {
    wasm,
    cache: { ttlMs: 0 },
    loadResource: async () => {
      requests++;
      return resource;
    },
  });
  const view = { z: 2, x: 1, y: 1, tileSize: 128 };
  const images = await Promise.all(Array.from({ length: 40 }, () => uncached.renderTile(view)));
  assert.equal(requests, 1);
  const next = await uncached.renderTile(view);
  assert.equal(requests, 2);
  for (const image of images) assert.deepEqual(image.data, next.data);
}

// A failed view can release its core while another core still needs the same tile.
let unblock!: () => void;
const blocked = new Promise<void>(resolve => { unblock = resolve; });
let sharedLoads = 0;
const partial = await MapRenderer.init(style, {
  wasm,
  cache: { ttlMs: 0 },
  loadResource: async url => {
    if (url !== 't/3/0/3') throw new Error('other tile failed');
    sharedLoads++;
    await blocked;
    return tile;
  },
});
const failed = partial.renderView({ center: [-135, 0], zoom: 3, width: 200, height: 200 });
const survivor = partial.renderTile({ z: 3, x: 0, y: 3, tileSize: 512 });
await assert.rejects(failed, /other tile failed/);
assert.equal(sharedLoads, 1);
unblock();
await survivor;
assert.equal(sharedLoads, 1);

// A new TTL generation must not inherit an older in-flight response for the same URL.
let finishOld!: () => void;
const oldResponse = new Promise<void>(resolve => { finishOld = resolve; });
let generations = 0;
const rotating = await MapRenderer.init(style, {
  wasm,
  cache: { ttlMs: 5 },
  loadResource: async () => {
    if (++generations === 1) await oldResponse;
    return tile;
  },
});
const oldRender = rotating.renderTile(child(0));
await sleep(15);
const newRender = rotating.renderTile(child(0));
await sleep(0);
assert.equal(generations, 2);
finishOld();
await Promise.all([oldRender, newRender]);
assert.equal(generations, 2);
console.log('ok: concurrent zero TTL, released cores and in-flight expiry');

// At zero TTL, overlapping renders share a core (up to 16), and the last to finish frees it.
const counted = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const coreCalls = { created: 0, freed: 0 };
const instantiate = WebAssembly.instantiate;
let overlapping: MapRenderer;
try {
  (WebAssembly as { instantiate: unknown }).instantiate = async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    const count = (name: string, key: keyof typeof coreCalls) => (...args: number[]) => {
      coreCalls[key]++;
      return (exports[name] as (...a: number[]) => number)(...args);
    };
    return {
      exports: {
        ...exports,
        renderer_new: count('renderer_new', 'created'),
        renderer_free: count('renderer_free', 'freed'),
      },
    };
  };
  overlapping = await MapRenderer.init(style, { wasm: counted, cache: { ttlMs: 0 }, loadResource: async () => tile });
} finally {
  WebAssembly.instantiate = instantiate;
}
const shared = await Promise.all(Array.from({ length: 20 }, (_, i) => overlapping.renderTile({ z: 3, x: i % 8, y: 3, tileSize: 128 })));
assert.deepEqual(coreCalls, { created: 2, freed: 2 });
await overlapping.renderTile({ z: 3, x: 0, y: 3, tileSize: 128 });
assert.deepEqual(coreCalls, { created: 3, freed: 3 });
assert.equal(shared.length, 20);
console.log('ok: overlapping zero TTL renders share a core');

// A trap inside nested byte transfers must not call back into the allocator
// or release tile data on the broken instance.
{
  const instantiate = WebAssembly.instantiate;
  let trapped = false;
  const cleanup: string[] = [];
  try {
    WebAssembly.instantiate = (async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
      const { exports } = await instantiate(module, imports);
      const api = exports as Record<string, (...args: number[]) => number>;
      return { exports: {
        ...exports,
        renderer_provide() {
          trapped = true;
          throw new WebAssembly.RuntimeError('simulated tile trap');
        },
        dealloc(...args: number[]) {
          if (trapped) cleanup.push('dealloc');
          else api.dealloc(...args);
        },
        renderer_trim_tiles() { cleanup.push('trim'); },
      } };
    }) as unknown as typeof WebAssembly.instantiate;
    const r = await MapRenderer.init(remote, {
      wasm, cache: { tiles: 'none' }, loadResource: async () => metadata,
    });
    await assert.rejects(r.renderTile(child(0)), /simulated tile trap/);
    assert.ok(trapped);
    assert.deepEqual(cleanup, []);
  } finally {
    WebAssembly.instantiate = instantiate;
  }
}

// Non-LRU tile retention discards buckets after each render, so it disables
// bucket retention during the render as well.
{
  const instantiate = WebAssembly.instantiate;
  const keepCalls: Record<string, number[]> = {};
  let current = '';
  try {
    WebAssembly.instantiate = (async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
      const { exports } = await instantiate(module, imports);
      const api = exports as Record<string, (...args: number[]) => number>;
      return { exports: {
        ...exports,
        renderer_set_keep_buckets(handle: number, keep: number) {
          keepCalls[current].push(keep);
          api.renderer_set_keep_buckets(handle, keep);
        },
      } };
    }) as unknown as typeof WebAssembly.instantiate;
    for (const tiles of ['none', 'parent', 'lru'] as const) {
      current = tiles;
      keepCalls[tiles] = [];
      const r = await MapRenderer.init(remote, {
        wasm,
        cache: { tiles },
        loadResource: async url => (url === 'metadata' ? metadata : tile),
      });
      await r.renderTile(child(0));
    }
    assert.deepEqual(keepCalls, { none: [0], parent: [0], lru: [] });
  } finally {
    WebAssembly.instantiate = instantiate;
  }
}
console.log('ok: non-LRU tile retention disables bucket retention');
