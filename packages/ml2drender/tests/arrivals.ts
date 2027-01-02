import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { setImmediate as nextTurn, setTimeout as sleep } from 'node:timers/promises';
import { StyleSnapshot } from '../src/api.ts';
import { Arrivals, glyphPattern } from '../src/arrivals.ts';
import { createCache, MapRenderer, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const view = { center: [0, 0] as [number, number], zoom: 0, width: 128, height: 64 };
const style: StyleSpecification = {
  version: 8, glyphs: 'asset+test://{fontstack}?range={range}',
  sources: { a: { type: 'geojson', data: 'a' }, b: { type: 'geojson', data: 'b' } },
  layers: ['a', 'b'].map(source => ({
    id: source, type: 'symbol', source,
    layout: { 'text-field': source.toUpperCase(), 'text-font': ['Test'], 'text-allow-overlap': true },
  })),
};
const point = (x: number) => new TextEncoder().encode(JSON.stringify({ type: 'Point', coordinates: [x, 0] }));
const a = point(-20), b = point(20);
// Two glyphs in one range. The core only retains the requested subset.
function field(tag: number, values: number[]) {
  const n = values.length;
  const length = n < 128 ? [n] : [128 + n % 128, n >> 7];
  return [tag * 8 + 2, ...length, ...values];
}
const font = new Uint8Array(field(1, [65, 66].flatMap(cp => field(3, [
  8, cp, ...field(2, Array(100).fill(255)), 24, 4, 32, 4, 40, 6, 48, 20, 56, 10,
]))));
const glyph = 'asset+test://Test?range=0-255';
const load = (url: string) => url === 'a' ? a : url === 'b' ? b : font;
const baseline = await MapRenderer.init(style, { wasm, loadResource: async url => load(url) });
const expected = (await baseline.renderView(view)).data;
baseline.dispose();
assert.ok(expected.some(x => x));

test('early glyph delivery and late code points share bytes only within a draw', {timeout: 3000}, async () => {
  let started = Promise.withResolvers<void>();
  let late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  let calls = 0;
  const r = await MapRenderer.init(style, { wasm, overlapGlyphs: true, cache: { ttlMs: 0 }, loadResource: async url => {
    if (url === 'a') return a;
    if (url === 'b') return late.promise;
    assert.equal(url, glyph);
    calls++;
    started.resolve();
    return font;
  }});
  for (let i = 1; i <= 2; i++) {
    const drawing = r.renderView(view);
    await started.promise;
    await nextTurn();
    late.resolve(b);
    assert.deepEqual((await drawing).data, expected);
    assert.equal(calls, i);
    started = Promise.withResolvers<void>();
    late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  }
  r.dispose();
});

test('only Mercator tiles without a margin overlap glyphs by default', {timeout: 5000}, async () => {
  const tile = { z: 0, x: 0, y: 0, tileSize: 128 };
  const size = 2 * Math.PI * 6378137;
  const crs = {
    projjson: {
      type: 'ProjectedCRS', name: 'WGS 84 / Pseudo-Mercator',
      base_crs: { name: 'WGS 84', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
      conversion: { method: { name: 'Popular Visualisation Pseudo Mercator' }, parameters: [] },
      coordinate_system: { axis: [{ name: 'X', direction: 'east', unit: 'metre' }, { name: 'Y', direction: 'north', unit: 'metre' }] },
    },
    tileMatrixSet: { origin: [-size / 2, size / 2] as [number, number], extentAtZoom0: size },
  };
  // Whether the glyphs of `a` are requested while `b` is still loading.
  for (const [overlapGlyphs, kind, early] of [
    [undefined, 'tile', true], [undefined, 'view', false], [undefined, 'margin', false], [undefined, 'projected', false],
    [true, 'tile', true], [true, 'view', true], [true, 'margin', true], [true, 'projected', true],
    [false, 'tile', false], [false, 'view', false],
  ] as const) for (const ttlMs of [0, Infinity]) {
    const late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
    const calls: string[] = [];
    const r = await MapRenderer.init(style, { wasm, overlapGlyphs, cache: { ttlMs }, loadResource: async url => {
      calls.push(url);
      return url === 'b' ? late.promise : load(url);
    }});
    const draw = (r: MapRenderer) => kind === 'view' ? r.renderView(view)
      : kind === 'projected' ? r.projected(crs).renderTile(tile)
      : r.renderTile(kind === 'margin' ? { ...tile, margin: 16 } : tile);
    const drawing = draw(r);
    await sleep(30);
    const label = `${overlapGlyphs} ${kind} ${ttlMs}`;
    assert.equal(calls.includes(glyph), early, label);
    late.resolve(b);
    const image = await drawing;
    assert.equal(calls.filter(url => url === glyph).length, 1, label);
    // Every resource is at hand for this one, so nothing can arrive early.
    const plain = await MapRenderer.init(style, { wasm, overlapGlyphs: false, loadResource: async url => load(url) });
    assert.deepEqual(image.data, (await draw(plain)).data, label);
    plain.dispose();
    r.dispose();
  }
});

test('aborting one overlapping draw leaves its sibling and shared downloads alive', {timeout: 3000}, async () => {
  const started = Promise.withResolvers<void>(), late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  const signals: AbortSignal[] = [];
  const calls: string[] = [];
  const r = await MapRenderer.init(style, { wasm, overlapGlyphs: true, loadResource: async (url, signal) => {
    calls.push(url);
    signals.push(signal!);
    if (url === glyph) started.resolve();
    return url === 'b' ? late.promise : load(url);
  }});
  const controller = new AbortController();
  const first = r.renderView({ ...view, center: [4, 0] }, { signal: controller.signal });
  const second = r.renderView(view);
  await started.promise;
  controller.abort();
  await assert.rejects(first, {name: 'AbortError'});
  assert.ok(signals.every(signal => !signal.aborted));
  late.resolve(b);
  assert.deepEqual((await second).data, expected);
  assert.deepEqual(calls.sort(), ['a', glyph, 'b']);
  r.dispose();
});

test('aborting the only draw detaches pending tile and glyph requests', {timeout: 3000}, async () => {
  const started = Promise.withResolvers<void>();
  const signals: AbortSignal[] = [];
  const r = await MapRenderer.init(style, { wasm, overlapGlyphs: true, loadResource: async (url, signal) => {
    if (url === 'a') return a;
    signals.push(signal!);
    if (url === glyph) started.resolve();
    return new Promise<never>((_, reject) => signal!.addEventListener('abort', () => reject(signal!.reason)));
  }});
  const controller = new AbortController();
  const drawing = r.renderView(view, {signal: controller.signal});
  await started.promise;
  controller.abort();
  await assert.rejects(drawing, {name: 'AbortError'});
  assert.equal(signals.length, 2);
  assert.ok(signals.every(signal => signal.aborted));
  r.dispose();
});

test('an early glyph error rejects before the late source arrives and can be retried', {timeout: 3000}, async () => {
  const late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  let fail = true;
  let source: AbortSignal | undefined;
  const r = await MapRenderer.init(style, { wasm, overlapGlyphs: true, loadResource: async (url, signal) => {
    if (url === 'b') source = signal;
    if (url === glyph && fail) throw new Error('font unavailable');
    return url === 'b' ? late.promise : load(url);
  }});
  await assert.rejects(r.renderView(view), /font unavailable/);
  assert.ok(source?.aborted, 'a glyph failure releases the pending source from the previous round');
  fail = false;
  late.resolve(b);
  assert.deepEqual((await r.renderView(view)).data, expected);
  r.dispose();
});

test('more than 32 separate tile arrivals are progress', {timeout: 5000}, async () => {
  const tiles = new Map<string, ReturnType<typeof Promise.withResolvers<null>>>();
  const r = await MapRenderer.init({
    version: 8, glyphs: style.glyphs, sources: { v: { type: 'vector', tiles: ['t/{z}/{x}/{y}'] } },
    layers: [{ id: 'label', type: 'symbol', source: 'v', 'source-layer': 'l', layout: { 'text-field': 'A' } }],
  }, { wasm, overlapGlyphs: true, loadResource: async url => {
    assert.ok(!tiles.has(url));
    const pending = Promise.withResolvers<null>();
    tiles.set(url, pending);
    return pending.promise;
  }});
  const backend = (r as any).backend;
  const w = backend.wasm;
  let checks = 0;
  backend.wasm = { ...w, renderer_needs(handle: number) {
    checks++;
    return w.renderer_needs(handle);
  }};
  const drawing = r.renderView({ ...view, zoom: 6, width: 3072, height: 3072 });
  await nextTurn();
  assert.ok(tiles.size > 32);
  for (const tile of tiles.values()) {
    tile.resolve(null);
    await sleep(7);
  }
  assert.equal((await drawing).width, 3072);
  assert.ok(checks > 32);
  r.dispose();
});

test('a large range set can start before the final tile even with no retention', async () => {
  const draw = new Arrivals(0);
  const pattern = glyphPattern(style.glyphs)!;
  const many = Array.from({ length: 231 }, (_, i) => glyph.replace('0-255', `${256 * i}-${256 * i + 255}`));
  assert.ok(pattern.test(glyph));
  assert.ok(!pattern.test('assett test://Test?range=0-255'));
  const calls: string[] = [];
  const late = Promise.withResolvers<void>();
  const pending = draw.wait([...many, 'tile'], pattern, async (url, cache) => {
    if (url === 'tile') return late.promise;
    assert.equal(cache, draw);
    calls.push(url);
  });
  assert.deepEqual(calls, many);
  late.resolve();
  await pending;
  draw.close();
});

test('retention counts whole backing buffers and ends at close', () => {
  const draw = new Arrivals(16);
  draw.remember('large', new Uint8Array(17).subarray(0, 1));
  assert.equal(draw.lookup('large'), undefined);
  const first = new Uint8Array(10).subarray(0, 1);
  const second = new Uint8Array(6);
  draw.remember('a', first);
  draw.remember('a', first);
  draw.remember('b', second);
  draw.remember('c', new Uint8Array(1));
  assert.equal(draw.lookup('a'), first);
  assert.equal(draw.lookup('b'), second);
  assert.equal(draw.lookup('c'), undefined);
  draw.close();
  assert.equal(draw.lookup('a'), undefined);
  const closed = new Arrivals(16);
  closed.close();
  closed.remember('late', first);
  assert.equal(closed.lookup('late'), undefined);
});

test('early range buffers respect the per-draw TTL budgets', {timeout: 3000}, async () => {
  for (const [ttlMs, mib] of [[300_000, 32], [0, 1]]) {
    for (const extra of [0, 1]) {
      const backing = new Uint8Array(mib * 2 ** 20 + extra);
      backing.set(font);
      const response = backing.subarray(0, font.length);
      const started = Promise.withResolvers<void>(), late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
      let calls = 0;
      const r = await MapRenderer.init(style, { wasm, overlapGlyphs: true, cache: { ttlMs }, loadResource: async url => {
        if (url === 'a') return a;
        if (url === 'b') return late.promise;
        assert.equal(url, glyph);
        calls++;
        started.resolve();
        return response;
      }});
      const drawing = r.renderView(view);
      await started.promise;
      await nextTurn();
      late.resolve(b);
      assert.deepEqual((await drawing).data, expected);
      // With a TTL the core keeps the file as well.
      assert.equal(calls, ttlMs ? 1 : 1 + extra);
      r.dispose();
    }
  }
});

test('the guard still rejects repeated requests without progress', async () => {
  const draw = new Arrivals(0);
  const pattern = glyphPattern(style.glyphs)!;
  const repeat = () => draw.wait(['stuck'], pattern, async () => {});
  await repeat();
  for (let i = 1; i < 32; i++) await repeat();
  await assert.rejects(repeat(), /did not settle/);
});

// The same labels over an image, which cannot add characters.
const withImage: StyleSpecification = {
  ...style,
  sources: { ...style.sources, i: { type: 'image', url: 'image', coordinates: [[-10, 10], [10, 10], [10, -10], [-10, -10]] } },
  layers: [{ id: 'i', type: 'raster', source: 'i' }, ...style.layers],
};

test('a custom batch overlaps a slower source without labels', {timeout: 3000}, async () => {
  const shared = createCache();
  const started = Promise.withResolvers<void>(), image = Promise.withResolvers<null>();
  const batches: number[][] = [];
  const r = await MapRenderer.init(withImage, {
    wasm, overlapGlyphs: true, cache: { ttlMs: 0, shared },
    loadResource: async url => url === 'image' ? image.promise : url === 'b' ? b : a,
    loadGlyphs: async requests => {
      batches.push(requests[0]!.codepoints);
      started.resolve();
      return [font];
    },
  });
  try {
    const drawing = r.renderView(view);
    await started.promise;
    assert.deepEqual(batches, [[65, 66]]);
    image.resolve(null);
    assert.deepEqual((await drawing).data, expected);
    assert.equal(batches.length, 1);
  } finally {
    r.dispose();
    shared.dispose();
  }
});

test('a custom batch waits for the last source with labels', {timeout: 3000}, async () => {
  const late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  const batches: number[][] = [];
  const r = await MapRenderer.init(style, {
    wasm, overlapGlyphs: true,
    loadResource: async url => url === 'b' ? late.promise : a,
    loadGlyphs: async requests => {
      batches.push(requests[0]!.codepoints);
      return [font];
    },
  });
  const drawing = r.renderView(view);
  await sleep(15);
  assert.deepEqual(batches, []);
  late.resolve(b);
  assert.deepEqual((await drawing).data, expected);
  assert.deepEqual(batches, [[65, 66]]);
  r.dispose();
});

test('the default still collects late code points in one custom batch', {timeout: 3000}, async () => {
  const late = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  const batches: number[][] = [];
  const r = await MapRenderer.init(style, {
    wasm, loadResource: async url => url === 'b' ? late.promise : a,
    loadGlyphs: async requests => {
      batches.push(requests[0].codepoints);
      return [font];
    },
  });
  const drawing = r.renderView(view);
  await sleep(15);
  assert.deepEqual(batches, []);
  late.resolve(b);
  assert.deepEqual((await drawing).data, expected);
  assert.deepEqual(batches, [[65, 66]]);
  r.dispose();
});

test('cancelling during a custom batch aborts both the glyphs and the slower source', {timeout: 3000}, async () => {
  const started = Promise.withResolvers<AbortSignal>();
  const pending = (signal: AbortSignal) => new Promise<never>((_, reject) =>
    signal.addEventListener('abort', () => reject(signal.reason), {once: true}));
  let source: AbortSignal | undefined;
  const r = await MapRenderer.init(withImage, {
    wasm, overlapGlyphs: true,
    loadResource: async (url, signal) => {
      if (url !== 'image') return load(url);
      source = signal;
      return pending(signal!);
    },
    loadGlyphs: async (_, signal) => {
      started.resolve(signal);
      return pending(signal);
    },
  });
  const controller = new AbortController();
  const drawing = r.renderView(view, {signal: controller.signal});
  const glyphs = await started.promise;
  controller.abort();
  await assert.rejects(drawing, {name: 'AbortError'});
  assert.ok(source?.aborted && glyphs.aborted);
  r.dispose();
});

test('a source failure releases a pending custom glyph batch', {timeout: 3000}, async () => {
  const started = Promise.withResolvers<AbortSignal>();
  const image = Promise.withResolvers<null>();
  const r = await MapRenderer.init(withImage, {
    wasm, overlapGlyphs: true,
    loadResource: async url => url === 'image' ? image.promise : load(url),
    loadGlyphs: async (_, signal) => {
      started.resolve(signal);
      return new Promise<never>((_, reject) =>
        signal.addEventListener('abort', () => reject(signal.reason), {once: true}));
    },
  });
  const drawing = r.renderView(view);
  const glyphs = await started.promise;
  image.reject(new Error('image unavailable'));
  await assert.rejects(drawing, /image unavailable/);
  assert.ok(glyphs.aborted);
  r.dispose();
});

test('TileJSON unlocks tiles while the single custom glyph batch is pending', {timeout: 3000}, async () => {
  const started = Promise.withResolvers<void>(), release = Promise.withResolvers<void>();
  const tile = Promise.withResolvers<void>();
  const requests: string[] = [];
  const r = await MapRenderer.init({
    ...style,
    sources: { ...style.sources, terrain: { type: 'raster-dem', url: 'metadata' } },
    layers: [{ id: 'hill', type: 'hillshade', source: 'terrain' }, ...style.layers],
  }, {
    wasm, overlapGlyphs: true, cache: {ttlMs: 0},
    loadResource: async url => {
      requests.push(url);
      if (url === 'metadata') {
        await started.promise;
        return new TextEncoder().encode(JSON.stringify({tiles: ['dem/{z}/{x}/{y}']}));
      }
      if (url.startsWith('dem/')) {
        tile.resolve();
        return null;
      }
      return load(url);
    },
    loadGlyphs: async batch => {
      requests.push('glyphs');
      assert.deepEqual(batch[0].codepoints, [65, 66]);
      started.resolve();
      await release.promise;
      return [font];
    },
  });
  try {
    let finished = false;
    const drawing = r.renderView(view).then(image => { finished = true; return image; });
    await tile.promise;
    await nextTurn();
    assert.equal(finished, false);
    release.resolve();
    assert.deepEqual((await drawing).data, expected);
    assert.deepEqual(requests.sort(), ['a', 'b', 'dem/0/0/0', 'glyphs', 'metadata']);
  } finally {
    r.dispose();
  }
});

test('a batch error wakes the current round after a TileJSON arrival', {timeout: 3000}, async () => {
  const draw = new Arrivals(0, url => url === 'metadata');
  const glyphs = Promise.withResolvers<void>();
  const tile = Promise.withResolvers<void>();
  await draw.wait(['metadata'], undefined, async () => {}, () => [glyphs.promise]);
  assert.equal(draw.loadingGlyphs, true);
  const loading = draw.wait(['tile'], undefined, () => tile.promise);
  glyphs.reject(new Error('font unavailable'));
  await assert.rejects(loading, /font unavailable/);
  draw.close();
  tile.resolve();
});

test('source edits refresh TileJSON URLs without treating images as tile documents', () => {
  const snapshot = new StyleSnapshot(withImage);
  assert.equal(snapshot.isTileDocument('image'), false);
  assert.equal(snapshot.isTileDocument('a'), false);
  snapshot.record([{type: 'add-source', id: 'extra', source: {type: 'vector', url: 'meta'}}]);
  assert.equal(snapshot.isTileDocument('meta'), true);
  snapshot.record([{type: 'remove-source', id: 'extra'}]);
  assert.equal(snapshot.isTileDocument('meta'), false);
});

test('a static tile can paint below labels during slow range and batch requests', { timeout: 3000 }, async () => {
  const tile = { z: 0, x: 0, y: 0, tileSize: 128, pixelRatio: 1, margin: 0 };
  const map: StyleSpecification = {
    ...style,
    layers: [{ id: 'background', type: 'background', paint: { 'background-color': '#ffdd44' } }, ...style.layers],
  };
  const reference = await MapRenderer.init(map, { wasm, loadResource: async url => load(url) });
  const expected = (await reference.renderTile(tile)).data;
  reference.dispose();
  for (const batch of [false, true]) for (const slow of [false, true]) {
    const painted = Promise.withResolvers<void>();
    let calls = 0;
    const r = await MapRenderer.init(map, {
      wasm, overlapGlyphs: true, cache: { ttlMs: 0 },
      loadResource: async url => {
        if (slow && url === glyph) await painted.promise;
        return load(url);
      },
      loadGlyphs: batch ? async () => {
        if (slow) await painted.promise;
        return [font];
      } : undefined,
    });
    const backend = (r as any).backend;
    const w = backend.wasm;
    backend.wasm = { ...w, renderer_prepare_base(handle: number) {
      calls++;
      const result = w.renderer_prepare_base(handle);
      if (result) painted.resolve();
      return result;
    } };
    try {
      assert.deepEqual((await r.renderTile(tile)).data, expected);
      assert.equal(calls, slow ? 1 : 0);
    } finally {
      r.dispose();
    }
  }
});

test('a retained renderer can prepare the same tile again after cancellation', { timeout: 3000 }, async () => {
  const tile = { z: 0, x: 0, y: 0, tileSize: 128, margin: 0 };
  const map: StyleSpecification = {
    ...style,
    layers: [{ id: 'bg', type: 'background' }, ...style.layers],
  };
  let painted = Promise.withResolvers<void>();
  const r = await MapRenderer.init(map, {
    wasm, overlapGlyphs: true, cache: { ttlMs: Infinity },
    loadResource: async (url, signal) => {
      if (url !== glyph) return load(url);
      return new Promise<never>((_, reject) => {
        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
      });
    },
  });
  const backend = (r as any).backend;
  const w = backend.wasm;
  backend.wasm = { ...w, renderer_prepare_base(handle: number) {
    const result = w.renderer_prepare_base(handle);
    if (result) painted.resolve();
    return result;
  } };
  try {
    for (let i = 0; i < 2; i++) {
      painted = Promise.withResolvers<void>();
      const controller = new AbortController();
      const draw = r.renderTile(tile, { signal: controller.signal });
      await painted.promise;
      controller.abort();
      await assert.rejects(draw, { name: 'AbortError' });
    }
  } finally {
    r.dispose();
  }
});

test('overlapping tiles share the glyph batch but keep their own output sizes', { timeout: 3000 }, async () => {
  const tile = { z: 0, x: 0, y: 0, tileSize: 128, pixelRatio: 1, margin: 0 };
  const other = { ...tile, pixelRatio: 2 };
  const map: StyleSpecification = {
    ...style,
    layers: [{ id: 'dot', type: 'circle', source: 'a' }, ...style.layers],
  };
  const reference = await MapRenderer.init(map, { wasm, loadResource: async url => load(url) });
  const first = await reference.renderTile(tile);
  const second = await reference.renderTile(other);
  reference.dispose();
  for (const ttlMs of [0, Infinity]) for (const afterPaint of [false, true]) {
    const started = Promise.withResolvers<void>(), painted = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    let batches = 0, attempts = 0;
    const r = await MapRenderer.init(map, {
      wasm, overlapGlyphs: true, cache: { ttlMs },
      loadResource: async url => load(url),
      loadGlyphs: async () => {
        batches++;
        started.resolve();
        await release.promise;
        return [font];
      },
    });
    const backend = (r as any).backend;
    const w = backend.wasm;
    backend.wasm = { ...w, renderer_prepare_base(handle: number) {
      attempts++;
      const result = w.renderer_prepare_base(handle);
      if (result) painted.resolve();
      return result;
    } };
    try {
      const one = r.renderTile(tile);
      await (afterPaint ? painted : started).promise;
      const two = r.renderTile(other);
      await sleep(5);
      release.resolve();
      const [a, b] = await Promise.all([one, two]);
      assert.deepEqual(a.data, first.data);
      assert.deepEqual(b.data, second.data);
      assert.equal(attempts, afterPaint ? 1 : 0);
      assert.equal(batches, 1);
    } finally {
      release.resolve();
      r.dispose();
    }
  }
});

test('one waiting output per Wasm instance, reusable after abort or render', { timeout: 5000 }, async () => {
  const tile = { z: 0, x: 0, y: 0, tileSize: 128, pixelRatio: 1, margin: 0 };
  const map: StyleSpecification = {
    ...style,
    layers: [{ id: 'dot', type: 'circle', source: 'a' }, ...style.layers],
  };
  const ref = await MapRenderer.init(map, { wasm, loadResource: async url => load(url) });
  const expected = (await ref.renderTile(tile)).data;
  ref.dispose();
  const start = async (module: WebAssembly.Module) => {
    const gate = Promise.withResolvers<void>();
    const attempt = Promise.withResolvers<number>();
    const controller = new AbortController();
    const r = await MapRenderer.init(map, {
      wasm: module, overlapGlyphs: true, cache: { ttlMs: 0 },
      loadResource: async url => load(url),
      loadGlyphs: async () => { await gate.promise; return [font]; },
    });
    const backend = (r as any).backend;
    const w = backend.wasm;
    backend.wasm = { ...w, renderer_prepare_base(handle: number) {
      const result = w.renderer_prepare_base(handle);
      attempt.resolve(result);
      return result;
    } };
    const image = r.renderTile(tile, { signal: controller.signal }).finally(() => r.dispose());
    return { gate, attempt, controller, image, memory: w.memory };
  };
  const other = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  const draws = await Promise.all(Array.from({ length: 8 }, () => start(wasm)));
  const parallel = await start(other);
  try {
    assert.ok(draws.every(d => d.memory === draws[0]!.memory));
    assert.notEqual(parallel.memory, draws[0]!.memory);
    const attempts = await Promise.all(draws.map(d => d.attempt.promise));
    assert.equal(attempts.filter(Boolean).length, 1);
    assert.equal(await parallel.attempt.promise, 1);
    const winner = draws[attempts.indexOf(1)]!;
    winner.controller.abort(new Error('cancel owner'));
    await assert.rejects(winner.image, /cancel owner/);
    for (let i = 0; i < 2; i++) {
      const next = await start(wasm);
      try {
        assert.equal(await next.attempt.promise, 1);
      } finally {
        next.gate.resolve();
      }
      assert.deepEqual((await next.image).data, expected);
    }
    for (const d of [...draws, parallel]) {
      d.gate.resolve();
      if (d !== winner) assert.deepEqual((await d.image).data, expected);
    }
  } finally {
    for (const d of [...draws, parallel]) d.gate.resolve();
  }
});
