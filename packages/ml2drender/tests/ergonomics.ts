// Lifecycle (`dispose`), cancellation (`AbortSignal`), per-frame status (`isLoading` / `isFading`),
// immediate `onError`, runtime style/layer edits (`setStyle`, `editLayers`, `set*`), and
// `ProjectedRenderer.{project, unproject}`.
// Run: node tests/ergonomics.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock } from 'node:test';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { type LayerEdit, MapRenderer } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

const polygonStyle: StyleSpecification = {
  version: 8,
  sources: {
    s: {
      type: 'geojson',
      data: {
        type: 'Feature',
        properties: { kind: 'a' },
        geometry: { type: 'Polygon', coordinates: [[[-40, -40], [40, -40], [40, 40], [-40, 40], [-40, -40]]] },
      },
    },
  },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#112233' } },
    { id: 'fill', type: 'fill', source: 's', paint: { 'fill-color': '#ff0000' } },
  ],
};
const centerPixel = (data: Uint8ClampedArray, size: number) => {
  const o = (Math.floor(size / 2) * size + Math.floor(size / 2)) * 4;
  return [data[o], data[o + 1], data[o + 2], data[o + 3]];
};
const view = { center: [0, 0] as [number, number], zoom: 1, width: 64, height: 64 };

// 1. Dynamic layer edits (paint, layout, filter, zoom-range, atomic rollback, ttlMs: 0 replay, toStyle sync).
{
  const r = await MapRenderer.init(polygonStyle, { wasm, cache: { ttlMs: Infinity } });
  const initial = await r.renderView(view);
  assert.equal(initial.isLoading, false);
  assert.equal(initial.isFading, false);
  assert.deepEqual(centerPixel(initial.data, 64), [255, 0, 0, 255]);

  await r.setPaintProperty('fill', 'fill-color', '#00ff00');
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  // Atomic rollback: valid edit + invalid edit must leave the green fill untouched.
  await assert.rejects(
    r.editLayers([
      { type: 'paint', id: 'fill', property: 'fill-color', value: '#0000ff' },
      { type: 'paint', id: 'fill', property: 'fill-opacity', value: -1 },
    ]),
  );
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  await r.setLayoutProperty('fill', 'visibility', 'none');
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0x11, 0x22, 0x33, 255]);
  await r.setLayoutProperty('fill', 'visibility', null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  await r.setFilter('fill', ['==', ['get', 'kind'], 'other']);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0x11, 0x22, 0x33, 255]);
  await r.setFilter('fill', null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  await r.setLayerZoomRange('fill', 5, null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0x11, 0x22, 0x33, 255]);
  await r.setLayerZoomRange('fill', null, null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  // Invalid NaN zoom bound is rejected cleanly before JSON serialization.
  await assert.rejects(r.setLayerZoomRange('fill', Number.NaN, null), RangeError);

  // `toStyle()` reflects applied edits.
  const lcc = {
    type: 'ProjectedCRS',
    base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
    conversion: {
      method: { name: 'Equidistant Cylindrical' },
      parameters: [{ name: 'Latitude of 1st standard parallel', value: 0 }, { name: 'Longitude of natural origin', value: 0 }],
    },
  };
  const projectedStyle = r.projected({ name: 'eqc', projjson: lcc }).toStyle({ tiles: (s) => `t/${s}/{z}/{x}/{y}` });
  const fillLayer = projectedStyle.layers.find((l) => l.id === 'fill') as { paint?: Record<string, unknown> };
  assert.equal(fillLayer.paint?.['fill-color'], '#00ff00');

  // Edits persist even across fresh cores when ttlMs is 0.
  const zeroTtl = await MapRenderer.init(polygonStyle, { wasm, cache: { ttlMs: 0 } });
  await zeroTtl.setPaintProperty('fill', 'fill-color', '#0000ff');
  assert.deepEqual(centerPixel((await zeroTtl.renderView(view)).data, 64), [0, 0, 255, 255]);

  r.dispose();
  zeroTtl.dispose();
}
console.log('ok: dynamic layer edits, rollback, toStyle sync, and ttlMs=0 replay');

// Observe the actual batches sent to a newly created core, separately from live edits.
{
  const batches: LayerEdit[][] = [];
  const instantiate = WebAssembly.instantiate;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module) => {
    const { exports } = await instantiate(module);
    const apply = exports.renderer_apply_layer_edits as (...args: number[]) => number;
    return { exports: {
      ...exports,
      renderer_apply_layer_edits(handle: number, ptr: number, len: number) {
        const bytes = new Uint8Array((exports.memory as WebAssembly.Memory).buffer, ptr, len);
        batches.push(JSON.parse(new TextDecoder().decode(bytes)));
        return apply(handle, ptr, len);
      },
    } };
  });
  const r = await MapRenderer.init(polygonStyle, { wasm, cache: { ttlMs: 100, reuseStyle: true } })
    .finally(() => spy.mock.restore());
  let now = 1;
  const clock = mock.method(performance, 'now', () => now);
  const expire = async () => {
    const live = (await r.renderView(view)).data;
    batches.length = 0;
    now += 100;
    assert.deepEqual((await r.renderView(view)).data, live);
    return batches.slice();
  };
  try {
    for (let i = 0; i < 100; i++) await r.setPaintProperty('fill', 'fill-color', i % 2 ? '#00ff00' : '#0000ff');
    const first = await expire();
    const green = { type: 'paint', id: 'fill', property: 'fill-color', value: '#00ff00' };
    assert.equal(first.length, 1);
    assert.deepEqual(first[0], [green]);

    // Reverting to the original declaration needs no replay.
    await r.setPaintProperty('fill', 'fill-color', '#ff0000');
    assert.deepEqual(await expire(), []);

    // Clearing an original property is itself an edit, and zoom bounds form a pair.
    await r.setLayerZoomRange('fill', 3, 12);
    const accepted: LayerEdit[] = [
      { type: 'zoom-range', id: 'fill', min: null, max: 8 },
      { type: 'paint', id: 'fill', property: 'fill-color', value: null },
      { type: 'paint', id: 'fill', property: 'fill-opacity', value: 0.5 },
      { type: 'layout', id: 'bg', property: 'visibility', value: 'none' },
      { type: 'filter', id: 'fill', filter: ['==', ['get', 'kind'], 'a'] },
    ];
    await r.editLayers([{ type: 'filter', id: 'fill', filter: false }, ...accepted]);
    await assert.rejects(r.editLayers([
      { type: 'filter', id: 'fill', filter: false },
      { type: 'paint', id: 'fill', property: 'fill-opacity', value: -1 },
    ]));
    const restored = await expire();
    assert.equal(restored.length, 1);
    assert.equal(restored[0].length, accepted.length);
    assert.deepEqual(new Set(restored[0]), new Set(accepted));
    await r.setStyle(polygonStyle);
    assert.deepEqual(await expire(), []);

    // A reset differs from the child's inherited declaration even when the
    // child's own JSON omits the key. Restoring the inherited value is a no-op.
    await r.setStyle({
      ...polygonStyle,
      layers: [
        { id: 'parent', type: 'fill', source: 's', minzoom: 4, maxzoom: 8, layout: { visibility: 'none' } },
        { id: 'child', ref: 'parent', paint: { 'fill-color': '#00ff00' } },
      ],
    } as unknown as StyleSpecification);
    const resets: LayerEdit[] = [
      { type: 'layout', id: 'child', property: 'visibility', value: null },
      { type: 'zoom-range', id: 'child', min: null, max: null },
    ];
    await r.editLayers(resets);
    assert.deepEqual(await expire(), [resets]);
    assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);
    const projected = r.projected({ name: 'eqc', projjson: {} }).toStyle({ tiles: () => 'tile' });
    assert.equal(projected.layers[0].layout?.visibility, 'none');
    assert.equal(projected.layers[1].layout?.visibility, undefined);
    await r.setLayoutProperty('child', 'visibility', 'none');
    await r.setLayerZoomRange('child', 4, 8);
    assert.deepEqual(await expire(), []);
  } finally {
    clock.mock.restore();
    r.dispose();
  }
}
console.log('ok: expired cores restore only the latest changes in one batch');

// 2. `setStyle` retains cached vector tiles while replacing layers and rejecting invalid styles atomically.
{
  const tile = new Uint8Array([26, 5, 10, 1, 108, 120, 2]);
  let tileFetches = 0;
  const tiledStyle = (bg: string): StyleSpecification => ({
    version: 8,
    sources: { v: { type: 'vector', tiles: ['t/{z}/{x}/{y}'] } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': bg } },
      { id: 'f', type: 'fill', source: 'v', 'source-layer': 'l', paint: { 'fill-color': '#ffffff' } },
    ],
  });
  const r = await MapRenderer.init(tiledStyle('#ff0000'), {
    wasm,
    cache: { ttlMs: Infinity },
    loadResource: async () => {
      tileFetches++;
      return tile;
    },
  });
  const first = await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 });
  assert.deepEqual(centerPixel(first.data, 32), [255, 0, 0, 255]);
  assert.equal(tileFetches, 1);

  await r.setStyle(tiledStyle('#0000ff'));
  const second = await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 });
  assert.deepEqual(centerPixel(second.data, 32), [0, 0, 255, 255]);
  assert.equal(tileFetches, 1, 'setStyle must keep compatible cached tiles');

  // Invalid style throws without disturbing the active blue style.
  await assert.rejects(r.setStyle({ version: 8, sources: {} } as unknown as StyleSpecification), /layers array/);
  assert.deepEqual(centerPixel((await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 })).data, 32), [0, 0, 255, 255]);
  r.dispose();
}
console.log('ok: setStyle retains cached tiles and rolls back invalid styles');

// 3. `AbortSignal`: pre-aborted, mid-fetch abort, and sibling isolation on shared downloads.
{
  const tiledStyle: StyleSpecification = {
    version: 8,
    sources: { v: { type: 'vector', tiles: ['t/{z}/{x}/{y}'] } },
    layers: [{ id: 'f', type: 'fill', source: 'v', 'source-layer': 'l' }],
  };
  let fetches = 0;
  let abortedSignals = 0;
  const gate = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  const r = await MapRenderer.init(tiledStyle, {
    wasm,
    cache: { ttlMs: Infinity },
    loadResource: async (_url, signal) => {
      fetches++;
      signal?.addEventListener('abort', () => { abortedSignals++; }, { once: true });
      started.resolve();
      await gate.promise;
      if (signal?.aborted) throw signal.reason;
      return null;
    },
  });

  // Pre-aborted signal fails immediately without invoking loadResource.
  const pre = new AbortController();
  pre.abort(new Error('pre-aborted'));
  await assert.rejects(r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 }, { signal: pre.signal }), /pre-aborted/);
  assert.equal(fetches, 0);

  // Two overlapping renders share one fetch: aborting only the first must not abort the second.
  const c1 = new AbortController();
  const c2 = new AbortController();
  const p1 = r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 }, { signal: c1.signal });
  const p2 = r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 }, { signal: c2.signal });
  await started.promise;
  assert.equal(fetches, 1);
  c1.abort(new Error('cancel-1'));
  await assert.rejects(p1, /cancel-1/);
  assert.equal(abortedSignals, 0, 'underlying fetch stays alive while sibling render awaits it');
  gate.resolve();
  const img2 = await p2;
  assert.equal(img2.width, 32);

  // When the sole waiter aborts, the underlying fetch signal is aborted too.
  const soloGate = Promise.withResolvers<void>();
  const soloStarted = Promise.withResolvers<void>();
  let soloAborted = false;
  const r2 = await MapRenderer.init(tiledStyle, {
    wasm,
    cache: { ttlMs: Infinity },
    loadResource: async (_url, signal) => {
      signal?.addEventListener('abort', () => { soloAborted = true; }, { once: true });
      soloStarted.resolve();
      await soloGate.promise;
      return null;
    },
  });
  const solo = new AbortController();
  const pSolo = r2.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 }, { signal: solo.signal });
  await soloStarted.promise;
  solo.abort(new Error('solo-cancel'));
  await assert.rejects(pSolo, /solo-cancel/);
  assert.equal(soloAborted, true, 'underlying fetch aborts when all waiters detach');
  soloGate.resolve();

  r.dispose();
  r2.dispose();
}
console.log('ok: AbortSignal cancellation and shared-fetch sibling isolation');

// 4. `dispose()` frees the WASM core immediately (or after an in-flight render) and is idempotent.
{
  const counted = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
  const calls = { created: 0, freed: 0 };
  const origInstantiate = WebAssembly.instantiate;
  try {
    (WebAssembly as { instantiate: unknown }).instantiate = async (m: WebAssembly.Module, imports?: WebAssembly.Imports) => {
      const { exports } = await origInstantiate(m, imports);
      const api = exports as Record<string, (...args: number[]) => number>;
      return {
        exports: {
          ...exports,
          renderer_new: (...args: number[]) => { calls.created++; return api.renderer_new(...args); },
          renderer_free: (...args: number[]) => { calls.freed++; return api.renderer_free(...args); },
        },
      };
    };
    const r = await MapRenderer.init(polygonStyle, { wasm: counted, cache: { ttlMs: Infinity } });
    await r.renderView(view);
    assert.deepEqual(calls, { created: 1, freed: 0 });
    r.dispose();
    assert.deepEqual(calls, { created: 1, freed: 1 });
    r.dispose(); // idempotent
    assert.deepEqual(calls, { created: 1, freed: 1 });
    await assert.rejects(r.renderView(view), /disposed/);
    await assert.rejects(r.setStyle(polygonStyle), /disposed/);
    await assert.rejects(r.setPaintProperty('fill', 'fill-color', '#fff'), /disposed/);
  } finally {
    WebAssembly.instantiate = origInstantiate;
  }
}
console.log('ok: dispose() frees WASM core immediately and rejects subsequent calls');

// 5. Progressive `RenderedImage.isLoading` and immediate `onError` callback.
{
  const tiledStyle: StyleSpecification = {
    version: 8,
    sources: { v: { type: 'vector', tiles: ['t/{z}/{x}/{y}'] } },
    layers: [{ id: 'f', type: 'fill', source: 'v', 'source-layer': 'l' }],
  };
  const errors: unknown[] = [];
  const invalidated = Promise.withResolvers<void>();
  const r = await MapRenderer.init(tiledStyle, {
    wasm,
    cache: { ttlMs: Infinity, tiles: 'lru' },
    onInvalidate: () => invalidated.resolve(),
    onError: (err) => errors.push(err),
    loadResource: async () => { throw new Error('boom-bg'); },
  });
  const frame = await r.renderView(view);
  assert.equal(frame.isLoading, true);
  assert.equal(r.isLoading, true);
  await invalidated.promise;
  assert.ok(errors.length >= 1);
  assert.ok(errors.every((e) => /boom-bg/.test(String(e))));
  // Because onError handled the error, the next renderView does not rethrow it.
  const next = await r.renderView(view);
  assert.equal(next.width, 64);
  r.dispose();
}
console.log('ok: per-frame isLoading and immediate onError callback');

// 6. `ProjectedRenderer.project` and `unproject`.
{
  const ortho = {
    type: 'ProjectedCRS',
    base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
    conversion: {
      method: { name: 'Orthographic' },
      parameters: [
        { name: 'Latitude of natural origin', value: 35 },
        { name: 'Longitude of natural origin', value: 139 },
      ],
    },
  };
  const r = await MapRenderer.init(polygonStyle, { wasm });
  const p = r.projected({ projjson: ortho });
  const xy = p.project([139.767, 35.681]);
  assert.ok(xy !== null);
  const ll = p.unproject(xy);
  assert.ok(ll !== null);
  assert.ok(Math.abs(ll[0] - 139.767) < 1e-6 && Math.abs(ll[1] - 35.681) < 1e-6, `round-trip mismatch: ${ll}`);
  // Far side of orthographic globe returns null.
  assert.equal(p.project([-41, -35]), null);
  assert.equal(p.unproject([1e9, 1e9]), null);
  assert.throws(() => p.project([Number.NaN, 0]), RangeError);
  assert.throws(() => p.unproject([Number.POSITIVE_INFINITY, 0]), RangeError);
  r.dispose();
}
console.log('ok: ProjectedRenderer.project and unproject');
