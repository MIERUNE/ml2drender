// Lifecycle (`dispose`), cancellation (`AbortSignal`), per-frame status (`isLoading` / `isFading`),
// immediate `onError`, the style and layer edits under a session, and
// `ProjectedRenderer.{project, unproject}`.
// Run: node tests/ergonomics.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock } from 'node:test';
import { setImmediate as nextTurn } from 'node:timers/promises';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { createMapSession, createMercatorMotion, fitMercatorBounds, type InitOptions, MapRenderer, type RenderedImage, type SessionOptions, transformMercatorView } from '../src/index.ts';
import { checkCamera } from './camera.ts';
import { ContinuousRenderer } from '../internal/continuous.ts';
import { checkDownloads } from './download-fuzz.ts';
import { editLayers, type LayerEdit, setFilter, setLayerZoomRange, setLayoutProperty, setPaintProperty, setStyle } from './edits.ts';
import { checkResourceErrors } from './resource-errors.ts';
import { createBrowserSession } from '../src/browser-entry.ts';
import { checkProjectedBatches, checkProjectedSession } from './projected-session.ts';
import { checkSession } from './session.ts';
import { checkTransitions } from './transitions.ts';
import { symbolResources } from './symbol-resources.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
await checkCamera(createMapSession({ wasm }), transformMercatorView, fitMercatorBounds, createMercatorMotion);
// The shared checks compare complete frames with those of the native package.
const complete = (options?: InitOptions) => createMapSession({ ...options, progressive: false, wasm });
await checkSession(complete);
await checkProjectedSession(complete({ queryable: true }), style => MapRenderer.init(style, { wasm }));
// A failed WebGPU open fetches the bundled CPU module. Serve the browser asset
// from disk for Node, which cannot fetch a file URL.
const cpuAsset = new URL('../wasm/ml2drender_wasm.wasm', import.meta.url);
const fallbackFetch = mock.method(globalThis, 'fetch', async (url: string) => {
  assert.equal(url, cpuAsset.href);
  return new Response(readFileSync(cpuAsset));
});
const fallbackSession = createBrowserSession({ wasm, renderer: 'webgpu', execution: 'main', queryable: true });
try {
  await checkProjectedBatches(fallbackSession, style => MapRenderer.init(style, { wasm }), true);
  assert.equal(fallbackFetch.mock.callCount(), 1);
} finally {
  fallbackFetch.mock.restore();
  fallbackSession.dispose();
}

// During a pause, only the revision with a pending draw needs to be cancelled on resume.
{
  const started = Promise.withResolvers<void>();
  const data = Promise.withResolvers<Uint8Array>();
  let requests = 0;
  const session = complete({ loadResource: async () => {
    requests++;
    started.resolve();
    return data.promise;
  } });
  const style: StyleSpecification = {
    version: 8, sources: { g: { type: 'geojson', data: 'test://pause' } },
    layers: [{ id: 'pin', type: 'circle', source: 'g' }],
  };
  const submit = (zoom: number) => session.submit({ style, view: { center: [0, 0], zoom, width: 16, height: 16 } });
  await submit(1);
  const pending = session.render();
  await started.promise;
  const abort = mock.method(AbortController.prototype, 'abort');
  try {
    for (let i = 0; i < 100; i++) assert.equal((await submit(2 + i % 2)).status, 'applied');
    assert.equal(await Promise.race([pending, nextTurn('still waiting')]), undefined);
    assert.equal(abort.mock.callCount(), 0);
    const resumed = session.render();
    data.resolve(new TextEncoder().encode('{"type":"FeatureCollection","features":[]}'));
    assert.ok(await resumed);
    assert.equal(requests, 1);
    assert.equal(abort.mock.callCount(), 1);
  } finally {
    abort.mock.restore();
    session.dispose();
  }
}
await checkTransitions(complete);
await checkDownloads((style, options) => MapRenderer.init(style, { ...options, wasm }));
await checkResourceErrors((style, options) => MapRenderer.init(style, { ...options, wasm }), complete);

// A picture beyond the 2 GiB of one Wasm allocation is rejected before it can crash the instance.
{
  const style: StyleSpecification = { version: 8, sources: {}, layers: [{ id: 'b', type: 'background' }] };
  const view = { center: [0, 0] as [number, number], zoom: 1, width: 30_000, height: 30_000 };
  const renderer = await MapRenderer.init(style, { wasm });
  await assert.rejects(renderer.renderView(view), { name: 'RangeError', message: /30000 x 30000 device pixels/ });
  await assert.rejects(renderer.renderView({ ...view, width: 11_586, height: 11_586, pixelRatio: 2 }), RangeError);
  assert.equal((await renderer.renderView({ ...view, width: 8, height: 8 })).width, 8, 'the renderer still works');
  const session = createMapSession({ wasm });
  await session.submit({ style, view });
  await assert.rejects(session.render(), RangeError);
  await session.submit({ style, view: { ...view, width: 8, height: 8 } });
  assert.equal((await session.render())?.image.width, 8);
  session.dispose();
}

// A stationary pointer follows presentation even when only the resources changed.
{
  const data = Promise.withResolvers<Uint8Array>();
  const session = createMapSession({ wasm, progressive: true, queryable: true, loadResource: () => data.promise });
  await session.submit({
    view: { center: [0, 0], width: 64, height: 64, zoom: 1 },
    style: { version: 8, sources: { g: { type: 'geojson', data: 'test://points' } },
      layers: [{ id: 'points', type: 'circle', source: 'g' }] },
  });
  const hover: number[] = [];
  session.presented.subscribe(map => { if (map) hover.push(map.queryRenderedFeatures([32, 32]).features.length); });
  const preview = await session.render(0);
  assert.ok(preview?.isLoading && session.presentFrame(preview, () => {}));
  const shown = session.presented.getSnapshot()!;
  data.resolve(new TextEncoder().encode(JSON.stringify({ type: 'Point', coordinates: [0, 0] })));
  await nextTurn();
  const settled = await session.render(1);
  assert.ok(settled && !settled.isLoading && !settled.image.isLoading && settled.revision === preview.revision);
  assert.deepEqual(hover, [0]);
  assert.equal(shown.queryRenderedFeatures().features.length, 0);
  assert.ok(session.present(settled, () => {}));
  assert.deepEqual(hover, [0, 1]);
  assert.equal(session.presented.getSnapshot()!.queryRenderedFeatures().sequence, settled.sequence);
  assert.throws(() => shown.queryRenderedFeatures(), /expired/);
  session.dispose();
}

// Sessions preview by default. Opting out, or a cache that cannot hold a preview, waits instead.
{
  const style: StyleSpecification = { version: 8, sources: { g: { type: 'geojson', data: 'test://points' } },
    layers: [{ id: 'points', type: 'circle', source: 'g' }] };
  const loaded = new TextEncoder().encode(JSON.stringify({ type: 'Point', coordinates: [0, 0] }));
  const cases: [SessionOptions, boolean][] = [
    [{}, true], [{ progressive: false }, false], [{ cache: { ttlMs: 0 } }, false], [{ cache: { tiles: 'none' } }, false],
  ];
  for (const [options, previews] of cases) {
    const data = Promise.withResolvers<Uint8Array>();
    const session = createMapSession({ ...options, wasm, loadResource: () => data.promise });
    await session.submit({ style, view: { center: [0, 0], width: 16, height: 16, zoom: 1 } });
    let frame: Awaited<ReturnType<typeof session.render>>;
    const drawing = session.render(0).then(f => { frame = f; });
    await nextTurn();
    assert.equal(!!frame, previews);
    data.resolve(loaded);
    await drawing;
    assert.equal(frame!.image.isLoading, previews);
    session.dispose();
  }
  const refused = createMapSession({ wasm, progressive: true, cache: { ttlMs: 0 } });
  assert.equal((await refused.submit({ style, view: { center: [0, 0], width: 16, height: 16, zoom: 1 } })).status, 'rejected');
  refused.dispose();
}

// A camera change during a draw shares its download on the same renderer.
// The native backend draws one at a time, so it stages a replacement instead.
{
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  let loads = 0;
  const point = { type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [0, 0] } };
  const moving = createMapSession({
    wasm, progressive: false, loadResource: async () => { loads++; await gate; return new TextEncoder().encode(JSON.stringify(point)); },
  });
  const style: StyleSpecification = {
    version: 8,
    sources: { g: { type: 'geojson', data: 'test://shared' } },
    layers: [{ id: 'point', type: 'circle', source: 'g', paint: { 'circle-color': '#ff0000' } }],
  };
  const camera = { center: [0, 0] as [number, number], width: 16, height: 16, zoom: 2 };
  assert.equal((await moving.submit({ style, view: camera })).status, 'applied');
  const superseded = moving.render();
  assert.equal(loads, 1);
  assert.equal((await moving.submit({ style, view: { ...camera, zoom: 3 } })).status, 'applied');
  const latest = moving.render();
  release();
  assert.equal(await superseded, undefined);
  const frame = await latest;
  assert.equal(frame?.revision, 2);
  assert.equal(loads, 1);
  assert.deepEqual([...frame.image.data.subarray((16 * 8 + 8) * 4, (16 * 8 + 8) * 4 + 4)], [255, 0, 0, 255]);
  moving.dispose();
  console.log('ok: a camera change joins the download of an outstanding draw');
}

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

// Initial validation must reject bad geometry before publication. On success
// the checked renderer is reused for the first draw, including its query index.
{
  const instantiate = WebAssembly.instantiate;
  let legacy = false;
  const calls: string[] = [];
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    const wrapped = { ...exports };
    if (legacy) delete wrapped.renderer_new_checked;
    for (const name of ['validate_style', 'renderer_new', 'renderer_new_checked']) {
      const fn = wrapped[name];
      if (typeof fn === 'function') wrapped[name] = (...args: number[]) => {
        calls.push(name);
        return fn(...args);
      };
    }
    return { exports: wrapped };
  });
  const run = async () => {
    const session = complete({ queryable: true });
    try {
      const style = structuredClone(polygonStyle);
      style.sources.s = { type: 'geojson', data: { type: 'Point', coordinates: [0] } };
      const rejected = await session.submit({ style, view });
      assert.equal(rejected.status, 'rejected');
      assert.equal(await session.render(), undefined);
      calls.length = 0;
      assert.equal((await session.submit({ style: polygonStyle, view })).status, 'applied');
      const frame = await session.render();
      assert.ok(frame && session.present(frame, () => {}));
      assert.deepEqual(calls, legacy ? ['validate_style', 'renderer_new'] : ['renderer_new_checked']);
      const hits = session.presented.getSnapshot()!.queryRenderedFeatures([32, 32]);
      assert.equal(hits.features[0].properties.kind, 'a');
      return { rejected, hits, data: frame.image.data };
    } finally {
      session.dispose();
    }
  };
  try {
    const checked = await run();
    legacy = true;
    assert.deepEqual(await run(), checked);
  } finally {
    spy.mock.restore();
  }
}

// Dragging a drawn feature must not restart the downloads of the map below it.
{
  const tile = Promise.withResolvers<Uint8Array | null>();
  let loads = 0, aborts = 0, instances = 0;
  const instantiate = WebAssembly.instantiate;
  WebAssembly.instantiate = ((module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    instances++;
    return instantiate(module, imports);
  }) as typeof WebAssembly.instantiate;
  const session = createMapSession({ wasm, loadResource: (_, signal) => {
    loads++;
    signal?.addEventListener('abort', () => { aborts++; });
    return tile.promise;
  } });
  const shape = (x: number): StyleSpecification['sources'][string] => ({
    type: 'geojson', data: { type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [x, 0] } },
  });
  const map = (x: number, extra = {}): StyleSpecification => ({ version: 8,
    sources: { tiles: { type: 'vector', tiles: ['test://{z}/{x}/{y}'], maxzoom: 0 }, drawn: shape(x), ...extra },
    layers: [{ id: 'roads', type: 'line', source: 'tiles', 'source-layer': 'roads' },
      { id: 'drawn', type: 'circle', source: 'drawn', paint: { 'circle-radius': 8, 'circle-color': 'red' } }] });
  const view = { center: [0, 0] as [number, number], width: 64, height: 64, zoom: 0 };
  try {
    for (const x of [90, 45, 0]) {
      assert.equal((await session.submit({ style: map(x), view })).status, 'applied');
      assert.ok((await session.render())?.image.isLoading);
    }
    // An added inline source downloads nothing either.
    assert.equal((await session.submit({ style: map(0, { more: shape(0) }), view })).status, 'applied');
    assert.ok((await session.render())?.image.isLoading);
    assert.deepEqual([instances, loads, aborts], [1, 1, 0]);
    tile.resolve(null);
    await nextTurn();
    const frame = await session.render();
    assert.ok(frame && !frame.image.isLoading);
    assert.deepEqual(centerPixel(frame.image.data, 64), [255, 0, 0, 255]);
  } finally {
    WebAssembly.instantiate = instantiate;
    session.dispose();
  }
}

// Count the actual transfers, including the retry after a stale feature state revision.
for (const legacy of [false, true]) {
  const instantiate = WebAssembly.instantiate;
  const calls: [number, number][] = [];
  let stale = false;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    const wrapped = { ...exports };
    if (legacy) delete wrapped.renderer_sync_feature_states;
    for (const name of ['renderer_sync_feature_states', 'renderer_set_feature_states']) {
      const fn = wrapped[name];
      if (typeof fn !== 'function') continue;
      wrapped[name] = (...args: number[]) => {
        const base = args.length === 4 ? args[1] : 0;
        calls.push([base, args.at(-1)!]);
        if (base && stale) return 0;
        return fn(...args);
      };
    }
    return { exports: wrapped };
  });
  const session = createMapSession({ wasm, immutable: true });
  try {
    const featureState = Array.from({ length: 1000 }, (_, id) => ({ source: 's', id, state: { selected: true } }));
    const changed = featureState.with(42, { source: 's', id: 42, state: { selected: false } });
    const bytes = (entries: unknown) => Buffer.byteLength(JSON.stringify(entries));
    const draw = async (values: typeof featureState) => {
      calls.length = 0;
      await session.submit({ style: polygonStyle, view, featureState: values });
      assert.equal(calls.length, 0);
      await session.render();
      return calls.slice();
    };
    assert.deepEqual(await draw(featureState), [[0, bytes(featureState)]]);
    assert.deepEqual(await draw(featureState), []);
    const updates = await draw(changed);
    if (legacy) {
      assert.deepEqual(updates, [[0, bytes(changed)]]);
    } else {
      assert.equal(updates.length, 1);
      assert.ok(updates[0][0] > 0);
      assert.equal(updates[0][1], bytes([changed[42]]));
      stale = true;
      const retry = await draw(featureState);
      assert.equal(retry.length, 2);
      assert.ok(retry[0][0] > 0);
      assert.deepEqual(retry[1], [0, bytes(featureState)]);
      assert.deepEqual(await draw(featureState.toReversed()), []);
    }
  } finally {
    session.dispose();
    spy.mock.restore();
  }
}

// Watch the actual Wasm boundary, including submissions during initialization.
{
  const ready = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  const instantiate = WebAssembly.instantiate;
  const calls: string[] = [];
  const clock: number[] = [];
  let stale = false;
  const imageWrites: { full: boolean; bytes: number }[] = [];
  let staleImages = false;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    started.resolve();
    await ready.promise;
    const { exports } = await instantiate(module, imports);
    const wrapped = { ...exports };
    for (const [name, fn] of Object.entries(exports)) {
      if (typeof fn !== 'function') continue;
      wrapped[name] = (...args: number[]) => {
        calls.push(name);
        if (name === 'renderer_render_frame_ms') clock.push(args[2]);
        if (stale && name === 'renderer_apply_layer_edits') {
          stale = false;
          // Simulate a client with an older base, leaving the real Wasm core intact.
          const bytes = new Uint8Array((exports.memory as WebAssembly.Memory).buffer, args[1], args[2]);
          const patch = JSON.parse(new TextDecoder().decode(bytes));
          assert.equal(patch.baseRevision, 2);
          patch.baseRevision = 1;
          bytes.set(new TextEncoder().encode(JSON.stringify(patch)));
        }
        if (name === 'renderer_sync_images') {
          imageWrites.push({ full: args[1] === 0, bytes: args[5] });
          if (staleImages && args[1]) return 0;
        }
        return fn(...args);
      };
    }
    return { exports: wrapped };
  });
  const session = createMapSession({ wasm });
  try {
    const first = session.submit({ style: polygonStyle, view });
    await started.promise;
    const latest = { style: polygonStyle, view: { ...view, zoom: 2 } };
    const replacement = session.submit(latest);
    assert.equal((await first).status, 'superseded');
    ready.resolve();
    assert.equal((await replacement).status, 'applied');
    assert.equal(spy.mock.callCount(), 1);
    await session.render(42);
    assert.deepEqual(clock, [42]);
    assert.ok(!calls.some(name => name.includes('feature_index') || name === 'renderer_enable_feature_queries'));
    calls.length = 0;
    for (let i = 0; i < 100; i++) await session.submit(structuredClone(latest));
    await session.submit({ ...latest, view, globalState: { active: true } });
    assert.equal(calls.length, 0);
    const style = structuredClone(polygonStyle);
    style.layers[1].paint = { 'fill-color': '#00ff00', 'fill-opacity': 0.5 };
    await session.submit({ style, view });
    assert.equal(calls.filter(name => name === 'renderer_apply_layer_edits').length, 1);
    style.layers.reverse();
    await session.submit({ style, view });
    assert.equal(calls.filter(name => name === 'renderer_set_style').length, 0);
    assert.equal(calls.filter(name => name === 'renderer_apply_layer_edits').length, 2);
    stale = true;
    style.layers.reverse();
    assert.equal((await session.submit({ style, view })).status, 'applied');
    assert.equal(stale, false);
    assert.equal(calls.filter(name => name === 'renderer_set_style').length, 1);
    assert.equal((await session.submit({ style, view })).status, 'unchanged');

    const overlay = { scope: 'selection', style: structuredClone(polygonStyle) };
    const input = { style: polygonStyle, view, overlays: [overlay] };
    calls.length = 0;
    assert.equal((await session.submit(input)).status, 'applied');
    assert.equal((await session.submit({ style: polygonStyle, view })).status, 'applied');
    assert.equal((await session.submit(input)).status, 'applied');
    assert.deepEqual(calls.filter(name => name.startsWith('renderer_') || name === 'validate_overlay'),
      Array(3).fill('renderer_apply_layer_edits'));
    calls.length = 0;
    for (let i = 0; i < 100; i++) assert.equal((await session.submit(structuredClone(input))).status, 'unchanged');
    const moved = { ...input, view: latest.view, overlays: [{ ...overlay, globalState: { enabled: true } }] };
    assert.equal((await session.submit(moved)).status, 'applied');
    assert.equal(calls.length, 0);
    overlay.style.layers[1].paint = { 'fill-color': 'green', 'fill-opacity': 0.75 };
    assert.equal((await session.submit(moved)).status, 'applied');
    assert.deepEqual(calls.filter(name => name.startsWith('renderer_') || name === 'validate_overlay'),
      ['renderer_apply_layer_edits']);

    calls.length = 0;
    Object.assign(overlay.style.sources.s, { data: { type: 'FeatureCollection', features: [] } });
    assert.equal((await session.submit(moved)).status, 'applied');
    assert.deepEqual(calls.filter(name => name.startsWith('renderer_') || name === 'validate_overlay'),
      ['renderer_apply_layer_edits']);
    calls.length = 0;
    Object.assign(overlay.style.sources.s, { promoteId: 'key' });
    assert.equal((await session.submit(moved)).status, 'applied');
    assert.equal(calls.filter(name => name === 'renderer_set_style').length, 1);

    calls.length = 0;
    for (const state of [{ active: { default: true } }, { active: { default: false } }, undefined]) {
      overlay.style.state = state;
      assert.equal((await session.submit(moved)).status, 'applied');
    }
    assert.deepEqual(calls.filter(name => name.startsWith('renderer_') || name === 'validate_overlay'),
      Array(3).fill('renderer_apply_layer_edits'));

    // When the first scope appears a raw base ID can be mistaken for
    // the new scoped ID. Keep those ambiguous transitions on the full path.
    const escaped = structuredClone(polygonStyle);
    escaped.layers[0].id = '@["selection","bg"]';
    await session.submit({ view, style: escaped });
    calls.length = 0;
    assert.equal((await session.submit({ view, style: escaped, overlays: [overlay] })).status, 'applied');
    assert.equal(calls.filter(name => name === 'renderer_set_style').length, 1);

    // The initial upload and a stale retry use the full set. Equal declarations
    // and camera changes send nothing. Deletion sends no pixel data.
    const icon = (n: number) => ({ width: n, height: n, data: new Uint8Array(n * n * 4) });
    const images = { large: icon(16), small: icon(2) };
    assert.equal((await session.submit({ ...moved, images })).status, 'applied');
    calls.length = 0;
    for (let i = 0; i < 100; i++) {
      assert.equal((await session.submit(structuredClone({ ...moved, images }))).status, 'unchanged');
    }
    const base = { ...moved, view };
    assert.equal((await session.submit({ ...base, images })).status, 'applied');
    assert.equal(calls.length, 0);
    images.small.data[0] = 1;
    assert.equal((await session.submit({ ...base, images })).status, 'applied');
    staleImages = true;
    images.small.data[0] = 2;
    assert.equal((await session.submit({ ...base, images })).status, 'applied');
    staleImages = false;
    assert.equal((await session.submit({ ...base, images: { large: images.large } })).status, 'applied');
    assert.deepEqual(imageWrites, [
      { full: true, bytes: 1040 }, { full: false, bytes: 16 },
      { full: false, bytes: 16 }, { full: true, bytes: 1040 },
      { full: false, bytes: 0 },
    ]);
    assert.deepEqual(calls.filter(name => name.startsWith('renderer_')), Array(4).fill('renderer_sync_images'));

    // Retire the underlying Wasm indexes even while the host retains every frame.
    calls.length = 0;
    const picking = createMapSession({ wasm, queryable: true });
    const indexes = () => calls.filter(name => name === 'renderer_take_feature_index').length
      - calls.filter(name => name === 'feature_index_free').length;
    await picking.submit({ style, view });
    const a = await picking.render();
    const b = await picking.render();
    const c = await picking.render();
    assert.ok(a && b && c && picking.present(a, () => {}));
    assert.throws(() => picking.present(c, () => { throw new Error('draw'); }), /draw/);
    assert.equal(indexes(), 3);
    assert.ok(picking.present(c, () => {}));
    assert.equal(indexes(), 1);
    const d = await picking.render();
    assert.equal(indexes(), 2);
    await picking.submit({ style, view: latest.view });
    assert.equal(indexes(), 1);
    assert.equal(picking.present(d!, () => assert.fail()), false);
    assert.equal(picking.present(b, () => assert.fail()), false);
    picking.dispose();
    assert.equal(indexes(), 0);
  } finally {
    ready.resolve();
    session.dispose();
    spy.mock.restore();
  }
}

// The sheet may arrive after a preview and an image-only submission.
// Removing the override reveals the cached entry without a new download.
{
  const load = await symbolResources(createMapSession({ wasm }));
  const wait = Promise.withResolvers<void>();
  let downloads = 0;
  const session = createMapSession({
    wasm, progressive: true,
    loadResource: async url => { downloads++; await wait.promise; return load(url); },
  });
  const style: StyleSpecification = { version: 8, sprite: 'sheet', sources: {}, layers: [
    { type: 'background', id: 'pattern', paint: { 'background-pattern': 'square' } },
  ] };
  const blue = [0, 0, 255, 255];
  const square = { width: 8, height: 8, data: Uint8Array.from(Array(64).fill(blue).flat()) };
  assert.equal((await session.submit({ style, view })).status, 'applied');
  assert.ok((await session.render())?.image.isLoading);
  assert.equal((await session.submit({ style, view, images: { square } })).status, 'applied');
  assert.deepEqual(centerPixel((await session.render())!.image.data, 64), blue);
  wait.resolve();
  await nextTurn();
  const ready = await session.render();
  assert.ok(ready && !ready.image.isLoading);
  assert.deepEqual(centerPixel(ready.image.data, 64), blue);
  assert.equal((await session.submit({ style, view })).status, 'applied');
  assert.deepEqual(centerPixel((await session.render())!.image.data, 64), [255, 0, 0, 255]);
  assert.equal(downloads, 2);
  session.dispose();
}

// Dragging an inline marker must keep both the loaded polygon and the pending
// point. The original download still has to invalidate the latest revision.
for (const diff of [false, true]) {
  const slow = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  const loads: string[] = [];
  let notifications = 0;
  const session = createMapSession({
    wasm, progressive: true,
    loadResource: async url => {
      loads.push(url);
      if (url === 'slow') return slow.promise;
      const source = polygonStyle.sources.s;
      assert.ok(source.type === 'geojson');
      return new TextEncoder().encode(JSON.stringify(source.data));
    },
  });
  const style = (lon: number): StyleSpecification => {
    const geometry = { type: 'Point' as const, coordinates: [lon, 0] };
    return {
      ...polygonStyle,
      sources: {
        s: { type: 'geojson', data: 'polygon' },
        remote: { type: 'geojson', data: 'slow' },
        marker: { type: 'geojson', data: diff ? {
          type: 'FeatureCollection', features: [{ type: 'Feature', id: 1, properties: {}, geometry }],
        } : geometry },
      },
      layers: [
        ...polygonStyle.layers,
        { id: 'marker', type: 'circle', source: 'marker', paint: { 'circle-color': '#00ff00' } },
        { id: 'remote', type: 'circle', source: 'remote', paint: { 'circle-color': '#0000ff' } },
      ],
    };
  };
  try {
    session.subscribe(() => { notifications++; });
    assert.equal((await session.submit({ style: style(10), view })).status, 'applied');
    assert.ok((await session.render())?.image.isLoading);
    await nextTurn();
    for (const lon of [0, 10]) {
      assert.equal((await session.submit({ style: style(lon), view })).status, 'applied');
      const frame = await session.render();
      assert.ok(frame?.image.isLoading);
      assert.equal(loads.length, 2, 'an inline edit must not restart either request');
      assert.deepEqual(centerPixel(frame.image.data, 64), lon === 0 ? [0, 255, 0, 255] : [255, 0, 0, 255]);
    }
    const before = notifications;
    slow.resolve(new TextEncoder().encode(JSON.stringify({ type: 'Point', coordinates: [0, 0] })));
    await nextTurn();
    assert.equal(notifications, before + 1);
    const ready = await session.render();
    assert.ok(ready && !ready.image.isLoading);
    assert.deepEqual(centerPixel(ready.image.data, 64), [0, 0, 255, 255]);
    assert.deepEqual(loads.sort(), ['polygon', 'slow']);
  } finally {
    session.dispose();
  }
}

// Editing text on an inline overlay can change the required glyph range.
// Share a range while it is needed and ignore its late failure after it changes.
{
  const old = Promise.withResolvers<null>();
  const current = Promise.withResolvers<null>();
  const urls: string[] = [];
  const errors: unknown[] = [];
  const session = createMapSession({
    wasm, progressive: true, onError: error => errors.push(error),
    loadResource: url => { urls.push(url); return urls.length === 1 ? old.promise : current.promise; },
  });
  const style: StyleSpecification = { version: 8, glyphs: 'fonts/{fontstack}/{range}.pbf', sources: {}, layers: [] };
  try {
    for (const text of ['A', 'B', '東']) {
      const result = await session.submit({ style, view, overlays: [{ scope: 'labels', style: {
        sources: { p: { type: 'geojson', data: {
          type: 'Feature', properties: { text }, geometry: { type: 'Point', coordinates: [0, 0] },
        } } },
        layers: [{ id: 'label', type: 'symbol', source: 'p', layout: {
          'text-field': ['get', 'text'], 'text-font': ['Test'],
        } }],
      } }] });
      assert.equal(result.status, 'applied');
      assert.ok((await session.render())?.image.isLoading);
    }
    assert.deepEqual(urls, ['fonts/Test/0-255.pbf', 'fonts/Test/26368-26623.pbf']);
    old.reject(new Error('obsolete range'));
    await nextTurn();
    assert.deepEqual(errors, []);
    assert.ok((await session.render())?.image.isLoading);
    current.resolve(null);
    await nextTurn();
    assert.equal((await session.render())?.image.isLoading, false);
  } finally {
    session.dispose();
  }
}

// A preview waits for notification. A replacement must stop listening to the
// old download, including when both source definitions use the same URL.
{
  const old = Promise.withResolvers<null>();
  const latest = Promise.withResolvers<null>();
  let loads = 0;
  let notifications = 0;
  const session = createMapSession({
    wasm, progressive: true, loadResource: () => ++loads === 1 ? old.promise : latest.promise,
  });
  session.subscribe(() => { notifications++; });
  const style = (maxzoom: number): StyleSpecification => ({
    ...polygonStyle, sources: { s: { type: 'geojson', data: 'polygon', maxzoom } },
  });
  await session.submit({ style: style(14), view });
  const preview = await session.render(0);
  assert.ok(preview?.image.isLoading && !preview.needsRedraw);
  await session.submit({ style: style(15), view });
  assert.ok((await session.render(1))?.image.isLoading);
  assert.equal(loads, 2);
  old.reject(new Error('obsolete'));
  await nextTurn();
  assert.equal(notifications, 2);
  latest.resolve(null);
  await nextTurn();
  assert.equal(notifications, 3);
  assert.equal((await session.render(2))?.image.isLoading, false);
  session.dispose();
}
// A late response must not fill the source after it became inline, even
// if the next revision goes back to the same URL.
{
  const old = Promise.withResolvers<Uint8Array>();
  const fresh = Promise.withResolvers<Uint8Array>();
  let loads = 0;
  const session = createMapSession({
    wasm, progressive: true, loadResource: () => ++loads === 1 ? old.promise : fresh.promise,
  });
  const url: StyleSpecification = {
    ...polygonStyle, sources: { s: { type: 'geojson', data: 'test://polygon' } },
  };
  const empty: StyleSpecification = {
    ...polygonStyle, sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } } },
  };
  const bytes = (style: StyleSpecification) => {
    const source = style.sources.s;
    assert.ok(source.type === 'geojson');
    return new TextEncoder().encode(JSON.stringify(source.data));
  };
  try {
    await session.submit({ style: url, view });
    assert.ok((await session.render())?.image.isLoading);
    await session.submit({ style: polygonStyle, view });
    assert.deepEqual(centerPixel((await session.render())!.image.data, 64), [255, 0, 0, 255]);
    await session.submit({ style: empty, view });
    assert.deepEqual(centerPixel((await session.render())!.image.data, 64), [17, 34, 51, 255]);
    await session.submit({ style: url, view });
    assert.ok((await session.render())?.image.isLoading);
    assert.equal(loads, 2);
    old.resolve(bytes(polygonStyle));
    await nextTurn();
    assert.ok((await session.render())?.image.isLoading);
    fresh.resolve(bytes(empty));
    await nextTurn();
    const frame = await session.render();
    assert.ok(frame && !frame.image.isLoading);
    assert.deepEqual(centerPixel(frame.image.data, 64), [17, 34, 51, 255]);
  } finally {
    session.dispose();
  }
}
// Expired resources stay on screen while they load again. Ages follow the injected clock, not `nowMs`.
for (const progressive of [true, false]) {
  let time = 0;
  let color = 'red';
  let fail = false;
  let loads = 0;
  let notices = 0;
  const errors: unknown[] = [];
  const point = () => new TextEncoder().encode(JSON.stringify({ type: 'Feature', properties: { color }, geometry: { type: 'Point', coordinates: [0, 0] } }));
  const session = createMapSession({
    wasm, progressive, cache: { ttlMs: 1000, clock: () => time }, onError: error => errors.push(error),
    loadResource: async () => { loads++; if (fail) throw new Error('offline'); return point(); },
  });
  session.subscribe(() => { notices++; });
  const input = (background: string): Parameters<typeof session.submit>[0] => ({
    view: { center: [0, 0], width: 16, height: 16, zoom: 1 },
    style: { version: 8, sources: { g: { type: 'geojson', data: 'test://point' } }, layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': background } },
      { id: 'dot', type: 'circle', source: 'g', paint: { 'circle-color': ['get', 'color'], 'circle-radius': 4 } },
    ] },
  });
  const settle = async () => { for (let i = 0; i < 4; i++) await nextTurn(); };
  const draw = async (nowMs: number) => {
    const { image } = (await session.render(nowMs))!;
    assert.equal(image.isLoading, false);
    return [centerPixel(image.data, 16), [...image.data.subarray(0, 4)]];
  };
  const red = [255, 0, 0, 255], blue = [0, 0, 255, 255], white = [255, 255, 255, 255];
  await session.submit(input('white'));
  await session.render(0);
  await settle();
  assert.deepEqual(await draw(0), [red, white]);
  assert.equal(loads, 1);
  // Hours of map time do not age the data.
  assert.deepEqual(await draw(1e7), [red, white]);
  assert.equal(loads, 1);

  // Expire in the middle of a transition.
  await session.submit(input('black'));
  await draw(1e7);
  color = 'blue';
  time = 1000;
  notices = 0;
  const [dot, background] = await draw(1e7 + 150);
  assert.deepEqual(dot, red);
  assert.ok(background[0] > 0 && background[0] < 255, 'the transition continues');
  assert.equal(loads, 2);
  await settle();
  assert.equal(notices, 1);
  assert.deepEqual(await draw(1e7 + 150), [blue, background]);
  assert.equal(loads, 2);

  // A failed refresh keeps the picture. Retries wait longer each time.
  fail = true;
  let expected = 2;
  for (const [at, requests] of [[2000, true], [2999, false], [3000, true], [4999, false], [5000, true]] as const) {
    time = at;
    await draw(1e7 + 500);
    await settle();
    if (requests) expected++;
    assert.equal(loads, expected, `at ${at}`);
    assert.equal(errors.length, expected - 2);
  }
  assert.equal(notices, 1);
  fail = false;
  color = 'red';
  time = 9000;
  assert.deepEqual((await draw(1e7 + 500))[0], blue);
  await settle();
  assert.equal(notices, 2);
  assert.deepEqual((await draw(1e7 + 500))[0], red);

  // A style change keeps an expired renderer too.
  time = 20000;
  await session.submit(input('white'));
  assert.deepEqual((await draw(1e7 + 500))[0], red);
  session.dispose();
}
console.log('ok: expired resources refresh in place');

// A host that draws once per notification still shows every tile that loads
// when another fails, whichever settles first. A failure must not cause a retry loop.
{
  const seed = createMapSession({ wasm });
  const size = 256;
  await seed.submit({
    view: { center: [0, 0], width: size, height: size, zoom: 0 },
    style: { version: 8, sources: {}, layers: [{ id: 'b', type: 'background', paint: { 'background-color': '#0000ff' } }] },
  });
  const tile = await (await seed.render())!.image.toPng();
  seed.dispose();
  for (const order of ['first', 'middle', 'last'] as const) {
    for (const handled of [true, false]) {
      const errors: unknown[] = [];
      const log = mock.method(console, 'error', (error: unknown) => { errors.push(error); });
      const requests = new Map<string, PromiseWithResolvers<Uint8Array>[]>();
      let time = 0;
      const session = createMapSession({
        wasm, progressive: true, cache: { clock: () => time }, onError: handled ? error => errors.push(error) : undefined,
        loadResource: url => {
          const request = Promise.withResolvers<Uint8Array>();
          requests.set(url, [...requests.get(url) ?? [], request]);
          return request.promise;
        },
      });
      let dirty = false;
      session.subscribe(() => { dirty = true; });
      let shown: RenderedImage | undefined;
      const flush = async () => {
        for (let i = 0; i < 4; i++) await nextTurn();
        while (dirty) {
          dirty = false;
          const frame = await session.render();
          if (frame) session.present(frame, image => { shown = image; });
        }
      };
      await session.submit({
        view: { center: [0, 0], width: 64, height: 64, zoom: 1 },
        style: { version: 8, sources: { t: { type: 'raster', tiles: ['t/{z}/{x}/{y}'], tileSize: size } },
          layers: [{ id: 'r', type: 'raster', source: 't', paint: { 'raster-fade-duration': 0 } }] },
      });
      await flush();
      const [bad, ...good] = [...requests.keys()].sort();
      assert.equal(good.length, 3);
      const failure = new Error('unavailable');
      if (order === 'first') { requests.get(bad)![0].reject(failure); await flush(); }
      for (const [i, url] of good.entries()) {
        if (order === 'middle' && i === 1) requests.get(bad)![0].reject(failure);
        requests.get(url)![0].resolve(tile);
      }
      await flush();
      if (order === 'last') { requests.get(bad)![0].reject(failure); await flush(); }
      const blue = () => [[16, 16], [48, 16], [16, 48], [48, 48]].map(([x, y]) => shown!.data[(y * 64 + x) * 4 + 2]);
      assert.deepEqual(blue().sort((a, b) => a - b), [0, 255, 255, 255], order);
      assert.deepEqual(errors, [failure], order);
      assert.equal(log.mock.callCount(), handled ? 0 : 1);
      assert.equal(shown!.isLoading, true);

      // A draw retries once the delay is over. A second failure stays quiet too.
      await session.render();
      assert.equal(requests.get(bad)!.length, 1);
      time = 1000;
      await session.render();
      const retry = requests.get(bad)!.at(-1)!;
      assert.equal(requests.get(bad)!.length, 2);
      retry.reject(failure);
      await flush();
      assert.equal(requests.get(bad)!.length, 2);
      time = 3000;
      await session.render();
      requests.get(bad)!.at(-1)!.resolve(tile);
      await flush();
      assert.deepEqual(blue(), [255, 255, 255, 255]);
      assert.equal(shown!.isLoading, false);
      session.dispose();
      log.mock.restore();
    }
  }

  // Host-owned recovery: retryPolicy 'manual', coalesced retryFailed() skipping 404/pending,
  // immediate backoff bypass, pan-away consumer cancellation, and disposal silence.
  {
    const errors: unknown[] = [];
    const requests = new Map<string, { deferred: PromiseWithResolvers<Uint8Array | null>; signal: AbortSignal }[]>();
    let time = 0;
    const session = createMapSession({
      wasm,
      progressive: true,
      retryPolicy: 'manual',
      cache: { clock: () => time },
      onError: error => errors.push(error),
      loadResource: (url, signal) => {
        const deferred = Promise.withResolvers<Uint8Array | null>();
        requests.set(url, [...requests.get(url) ?? [], { deferred, signal }]);
        return deferred.promise;
      },
    });
    let invalidations = 0;
    let dirty = false;
    session.subscribe(() => { invalidations++; dirty = true; });
    let shown: RenderedImage | undefined;
    const flush = async () => {
      for (let i = 0; i < 4; i++) await nextTurn();
      while (dirty) {
        dirty = false;
        const frame = await session.render();
        if (frame) session.present(frame, image => { shown = image; });
      }
    };
    const rasterStyle: StyleSpecification = {
      version: 8,
      sources: { t: { type: 'raster', tiles: ['m/{z}/{x}/{y}'], tileSize: size, minzoom: 2 } },
      layers: [{ id: 'r', type: 'raster', source: 't', paint: { 'raster-fade-duration': 0 } }],
    };
    await session.submit({ view: { center: [0, 0], width: 64, height: 64, zoom: 1 }, style: rasterStyle });
    await flush();
    const [bad, missing, pendingUrl, okUrl] = [...requests.keys()].sort();
    requests.get(okUrl)![0].deferred.resolve(tile);
    requests.get(missing)![0].deferred.resolve(null);
    const failure = new Error('transient-503');
    requests.get(bad)![0].deferred.reject(failure);
    await flush();
    assert.deepEqual(errors, [failure]);

    // With retryPolicy 'manual', advancing clock and redrawing never retries automatically.
    time = 120_000;
    await session.render();
    await session.render();
    assert.equal(requests.get(bad)!.length, 1);
    assert.equal(requests.get(missing)!.length, 1);
    assert.equal(requests.get(pendingUrl)!.length, 1);

    // Calling retryFailed() twice coalesces to one invalidation and one new attempt;
    // skips 404 (null) and still-pending URLs.
    const beforeInv = invalidations;
    assert.equal(session.retryFailed(), true);
    assert.equal(session.retryFailed(), false);
    assert.equal(invalidations, beforeInv + 1);
    await flush();
    assert.equal(requests.get(bad)!.length, 2);
    assert.equal(requests.get(missing)!.length, 1);
    assert.equal(requests.get(pendingUrl)!.length, 1);

    // Resolve the retried tile and the still-pending tile -> completes without a gesture.
    requests.get(bad)![1].deferred.resolve(tile);
    requests.get(pendingUrl)![0].deferred.resolve(tile);
    await flush();
    assert.equal(shown!.isLoading, false);
    assert.equal(session.retryFailed(), false);

    // Replacing the source with a new URL (or disposing) detaches and aborts the previous
    // core's in-flight subscriptions quietly, without reporting onError or waking the session.
    await session.submit({ view: { center: [-135, 60], width: 64, height: 64, zoom: 2 }, style: rasterStyle });
    await flush();
    const z3West = [...requests.keys()].filter(u => u.startsWith('m/3/'));
    assert.ok(z3West.length > 0);
    assert.ok(z3West.every(u => !requests.get(u)![0].signal.aborted));
    const replacementStyle: StyleSpecification = {
      version: 8,
      sources: { t2: { type: 'raster', tiles: ['n/{z}/{x}/{y}'], tileSize: 512 } },
      layers: [{ id: 'r2', type: 'raster', source: 't2', paint: { 'raster-fade-duration': 0 } }],
    };
    await session.submit({ view: { center: [0, 0], width: 64, height: 64, zoom: 0 }, style: replacementStyle });
    await flush();
    const nextUrls = [...requests.keys()].filter(u => u.startsWith('n/'));
    assert.equal(nextUrls.length, 1);
    assert.equal(requests.get(nextUrls[0])![0].signal.aborted, false);
    assert.equal(errors.length, 1, 'style replacement must not report aborted loads to onError');

    // Disposing aborts remaining in-flight downloads and silences retryFailed().
    const invBeforeDispose = invalidations;
    session.dispose();
    assert.equal(requests.get(nextUrls[0])![0].signal.aborted, true);
    assert.equal(session.retryFailed(), false);
    assert.equal(invalidations, invBeforeDispose);
  }

  // Default backoff mode also honors immediate retryFailed() before the 1s delay expires.
  {
    const requests = new Map<string, PromiseWithResolvers<Uint8Array>[]>();
    const time = 0;
    const session = createMapSession({
      wasm,
      progressive: true,
      cache: { clock: () => time },
      onError: () => {},
      loadResource: url => {
        const req = Promise.withResolvers<Uint8Array>();
        requests.set(url, [...requests.get(url) ?? [], req]);
        return req.promise;
      },
    });
    let dirty = false;
    session.subscribe(() => { dirty = true; });
    const flush = async () => {
      for (let i = 0; i < 4; i++) await nextTurn();
      while (dirty) {
        dirty = false;
        const frame = await session.render();
        if (frame) session.present(frame, () => {});
      }
    };
    await session.submit({
      view: { center: [0, 0], width: 64, height: 64, zoom: 0 },
      style: { version: 8, sources: { t: { type: 'raster', tiles: ['b/{z}/{x}/{y}'], tileSize: 512 } },
        layers: [{ id: 'r', type: 'raster', source: 't', paint: { 'raster-fade-duration': 0 } }] },
    });
    await flush();
    const url = [...requests.keys()][0];
    requests.get(url)![0].reject(new Error('offline'));
    await flush();
    // Still at time=0 (inside 1s backoff): normal render does not retry, retryFailed() does immediately.
    await session.render();
    assert.equal(requests.get(url)!.length, 1);
    assert.equal(session.retryFailed(), true);
    await flush();
    assert.equal(requests.get(url)!.length, 2);
    requests.get(url)![1].resolve(tile);
    await flush();
    assert.equal(session.presented.getSnapshot()!.isLoading, false);
    session.dispose();
  }
}
console.log('ok: session routing, host clock and progressive resource ownership');

// 1. Layer edits (paint, layout, filter, zoom-range, atomic rollback, ttlMs: 0 replay).
{
  const r = await ContinuousRenderer.init(polygonStyle, { wasm, cache: { ttlMs: Infinity } });
  const initial = await r.renderView(view);
  assert.equal(initial.isLoading, false);
  assert.equal(initial.isFading, false);
  assert.deepEqual(centerPixel(initial.data, 64), [255, 0, 0, 255]);

  await setPaintProperty(r, 'fill', 'fill-color', '#00ff00');
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  // Atomic rollback: valid edit + invalid edit must leave the green fill untouched.
  await assert.rejects(
    editLayers(r, [
      { type: 'paint', id: 'fill', property: 'fill-color', value: '#0000ff' },
      { type: 'paint', id: 'fill', property: 'fill-opacity', value: -1 },
    ]),
  );
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  await setLayoutProperty(r, 'fill', 'visibility', 'none');
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0x11, 0x22, 0x33, 255]);
  await setLayoutProperty(r, 'fill', 'visibility', null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  await setFilter(r, 'fill', ['==', ['get', 'kind'], 'other']);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0x11, 0x22, 0x33, 255]);
  await setFilter(r, 'fill', null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  await setLayerZoomRange(r, 'fill', 5, null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0x11, 0x22, 0x33, 255]);
  await setLayerZoomRange(r, 'fill', null, null);
  assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);

  // Invalid NaN zoom bound is rejected cleanly before JSON serialization.
  await assert.rejects(setLayerZoomRange(r, 'fill', Number.NaN, null), RangeError);

  // Edits persist even across fresh cores when ttlMs is 0.
  const zeroTtl = await ContinuousRenderer.init(polygonStyle, { wasm, cache: { ttlMs: 0 } });
  await setPaintProperty(zeroTtl, 'fill', 'fill-color', '#0000ff');
  assert.deepEqual(centerPixel((await zeroTtl.renderView(view)).data, 64), [0, 0, 255, 255]);

  r.dispose();
  zeroTtl.dispose();
}
console.log('ok: layer edits, rollback, and ttlMs=0 replay');

// Observe the actual batches sent to a newly created core, separately from live edits.
{
  const batches: LayerEdit[][] = [];
  const instantiate = WebAssembly.instantiate;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    const apply = exports.renderer_apply_layer_edits as (...args: number[]) => number;
    return { exports: {
      ...exports,
      renderer_apply_layer_edits(handle: number, ptr: number, len: number) {
        const bytes = new Uint8Array((exports.memory as WebAssembly.Memory).buffer, ptr, len);
        batches.push(JSON.parse(new TextDecoder().decode(bytes)).edits);
        return apply(handle, ptr, len);
      },
    } };
  });
  const r = await ContinuousRenderer.init(polygonStyle, { wasm, cache: { ttlMs: 100, reuseStyle: true } })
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
    for (let i = 0; i < 100; i++) await setPaintProperty(r, 'fill', 'fill-color', i % 2 ? '#00ff00' : '#0000ff');
    const first = await expire();
    const green = { type: 'paint', id: 'fill', property: 'fill-color', value: '#00ff00' };
    assert.equal(first.length, 1);
    assert.deepEqual(first[0], [green]);

    // Reverting to the original declaration leaves only the revision to restore.
    await setPaintProperty(r, 'fill', 'fill-color', '#ff0000');
    assert.deepEqual(await expire(), [[]]);

    // Clearing an original property is itself an edit, and zoom bounds form a pair.
    await setLayerZoomRange(r, 'fill', 3, 12);
    const accepted: LayerEdit[] = [
      { type: 'zoom-range', id: 'fill', min: null, max: 8 },
      { type: 'paint', id: 'fill', property: 'fill-color', value: null },
      { type: 'paint', id: 'fill', property: 'fill-opacity', value: 0.5 },
      { type: 'layout', id: 'bg', property: 'visibility', value: 'none' },
      { type: 'filter', id: 'fill', filter: ['==', ['get', 'kind'], 'a'] },
    ];
    await editLayers(r, [{ type: 'filter', id: 'fill', filter: false }, ...accepted]);
    await assert.rejects(editLayers(r, [
      { type: 'filter', id: 'fill', filter: false },
      { type: 'paint', id: 'fill', property: 'fill-opacity', value: -1 },
    ]));
    const restored = await expire();
    assert.equal(restored.length, 1);
    assert.equal(restored[0].length, accepted.length);
    assert.deepEqual(new Set(restored[0]), new Set(accepted));
    await setStyle(r, polygonStyle);
    assert.deepEqual(await expire(), []);

    // A reset differs from the child's inherited declaration even when the
    // child's own JSON omits the key. Restoring the inherited value is a no-op.
    await setStyle(r, {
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
    await editLayers(r, resets);
    assert.deepEqual(await expire(), [resets]);
    assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [0, 255, 0, 255]);
    await setLayoutProperty(r, 'child', 'visibility', 'none');
    await setLayerZoomRange(r, 'child', 4, 8);
    assert.deepEqual(await expire(), [[]]);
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

  await setStyle(r, tiledStyle('#0000ff'));
  const second = await r.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 });
  assert.deepEqual(centerPixel(second.data, 32), [0, 0, 255, 255]);
  assert.equal(tileFetches, 1, 'setStyle must keep compatible cached tiles');

  // Invalid style throws without disturbing the active blue style.
  await assert.rejects(setStyle(r, { version: 8, sources: {} } as unknown as StyleSpecification), /layers array/);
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
  let soloFetches = 0;
  const r2 = await MapRenderer.init(tiledStyle, {
    wasm,
    cache: { ttlMs: Infinity },
    loadResource: async (_url, signal) => {
      if (++soloFetches > 1) return null;
      signal?.addEventListener('abort', () => { soloAborted = true; }, { once: true });
      soloStarted.resolve();
      await soloGate.promise;
      signal?.throwIfAborted();
      return null;
    },
  });
  const solo = new AbortController();
  const pSolo = r2.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 }, { signal: solo.signal });
  await soloStarted.promise;
  solo.abort(new Error('solo-cancel'));
  // Retry before the original loader has acknowledged the abort.
  const retry = r2.renderTile({ z: 0, x: 0, y: 0, tileSize: 32 });
  await assert.rejects(pSolo, /solo-cancel/);
  assert.equal(soloAborted, true, 'underlying fetch aborts when all waiters detach');
  soloGate.resolve();
  assert.equal((await retry).width, 32);
  assert.equal(soloFetches, 2);

  r.dispose();
  r2.dispose();
}
console.log('ok: AbortSignal cancellation and shared-fetch sibling isolation');

// A loader can still deliver a missing response after its last waiter aborts.
// It must not mark the source as missing before the replacement response arrives.
{
  const source = polygonStyle.sources.s;
  assert.equal(source.type, 'geojson');
  const bytes = new TextEncoder().encode(JSON.stringify(source.data));
  const started = Promise.withResolvers<void>();
  const stale = Promise.withResolvers<null>();
  const fresh = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  let loads = 0;
  const r = await MapRenderer.init({
    ...polygonStyle, sources: { s: { type: 'geojson', data: 'polygon' } },
  }, {
    wasm,
    loadResource: () => {
      started.resolve();
      return ++loads === 1 ? stale.promise : fresh.promise;
    },
  });
  const controller = new AbortController();
  const first = r.renderView(view, { signal: controller.signal });
  await started.promise;
  controller.abort(new Error('cancel-polygon'));
  await assert.rejects(first, /cancel-polygon/);
  const retry = r.renderView(view);
  stale.resolve(null);
  fresh.resolve(bytes);
  assert.deepEqual(centerPixel((await retry).data, 64), [255, 0, 0, 255]);
  assert.equal(loads, 2);
  r.dispose();
}
console.log('ok: an aborted response cannot poison the next draw');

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
    await assert.rejects(setStyle(r, polygonStyle), /disposed/);
    await assert.rejects(setPaintProperty(r, 'fill', 'fill-color', '#fff'), /disposed/);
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
  const r = await ContinuousRenderer.init(tiledStyle, {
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

// A pan must quiet the departed request without cancelling it. A late tile can
// still be reused on the return trip, or fill a gap at a different zoom.
{
  const tiles: StyleSpecification = {
    version: 8,
    sources: { v: { type: 'vector', tiles: ['t/{z}/{x}/{y}'] } },
    layers: [{ id: 'p', type: 'circle', source: 'v', 'source-layer': 'p', paint: { 'circle-color': 'red' } }],
  };
  // MVT layer p, one point at (2048, 2048).
  const point = new Uint8Array([26, 19, 10, 1, 112, 18, 9, 24, 1, 34, 5, 9, 128, 32, 128, 32, 40, 128, 32, 120, 2]);
  const camera = (z: number, x: number, y: number) => {
    const n = 2 ** z;
    const lat = Math.atan(Math.sinh(Math.PI * (1 - 2 * (y + 0.5) / n))) * 180 / Math.PI;
    return { ...view, center: [(x + 0.5) / n * 360 - 180, lat] as [number, number], zoom: z };
  };
  const a = camera(3, 4, 4);
  const b = camera(3, 5, 4);
  // Hold the host's frame loop still. TileJSON unlocks the tile, which in
  // turn unlocks text. Neither step should need a render or presentation.
  const tileJson = new TextEncoder().encode(JSON.stringify({ tiles: ['t/{z}/{x}/{y}'] }));
  const labels: StyleSpecification = {
    ...tiles, sources: { v: { type: 'vector', url: 'meta' } }, glyphs: 'fonts/{fontstack}/{range}.pbf',
    layers: [...tiles.layers, {
      id: 'text', type: 'symbol', source: 'v', 'source-layer': 'p',
      layout: { 'text-field': 'A', 'text-font': ['Test'] },
    }],
  };
  // The demo's renderer runs in a worker. An invalidation may spend a full
  // round trip in the host before it can issue another renderView().
  for (const overlapGlyphs of [false, true]) {
    const meta = Promise.withResolvers<Uint8Array>();
    const font = Promise.withResolvers<Uint8Array | null>();
    const calls: string[] = [];
    const renderer = await ContinuousRenderer.init(labels, {
      wasm, overlapGlyphs, onInvalidate() {},
      loadResource(url) {
        calls.push(url);
        return url === 'meta' ? meta.promise : url.startsWith('t/') ? Promise.resolve(point) : font.promise;
      },
    });
    try {
      await renderer.renderView(a);
      assert.deepEqual(calls, ['meta']);
      meta.resolve(tileJson);
      await nextTurn();
      if (!overlapGlyphs) {
        assert.deepEqual(calls, ['meta']);
        continue;
      }
      assert.deepEqual(calls, ['meta', 't/3/4/4', 'fonts/Test/0-255.pbf']);
      await renderer.renderView(a);
      assert.equal(renderer.isLoading, true);
      font.resolve(null);
      await nextTurn();
      await renderer.renderView(a);
      assert.equal(renderer.isLoading, false);
      assert.equal(calls.length, 3);
    } finally {
      renderer.dispose();
    }
  }
  for (const handled of [true, false]) {
    const meta = Promise.withResolvers<Uint8Array>();
    const errors: unknown[] = [];
    const renderer = await ContinuousRenderer.init(labels, {
      wasm, overlapGlyphs: true, onInvalidate() {},
      onError: handled ? error => errors.push(error) : undefined,
      loadResource(url) {
        if (url === 'meta') return meta.promise;
        throw Error('early tile failed');
      },
    });
    try {
      await renderer.renderView(a);
      meta.resolve(tileJson);
      await nextTurn();
      if (handled) assert.match(String(errors[0]), /early tile failed/);
      else await assert.rejects(renderer.renderView(a), /early tile failed/);
    } finally {
      renderer.dispose();
    }
  }
  {
    // The same TileJSON can still be useful after a style change. Wait for
    // the new camera before expanding it into a concrete tile URL.
    const meta = Promise.withResolvers<Uint8Array>();
    const calls: string[] = [];
    const renderer = await ContinuousRenderer.init(labels, {
      wasm, overlapGlyphs: true, onInvalidate() {},
      loadResource(url) {
        calls.push(url);
        return url === 'meta' ? meta.promise : Promise.resolve(null);
      },
    });
    try {
      await renderer.renderView(a);
      await setStyle(renderer, { ...labels, layers: tiles.layers });
      meta.resolve(tileJson);
      await nextTurn();
      assert.deepEqual(calls, ['meta']);
      await renderer.renderView(b);
      assert.deepEqual(calls, ['meta', 't/3/5/4']);
    } finally {
      renderer.dispose();
    }
  }
  for (const custom of [false, true]) {
    const meta = Promise.withResolvers<Uint8Array>();
    const tile = Promise.withResolvers<Uint8Array>();
    const font = Promise.withResolvers<Uint8Array>();
    const calls: string[] = [];
    const session = createMapSession({
      wasm, queryable: true,
      loadResource: url => {
        calls.push(url);
        return url === 'meta' ? meta.promise : url.startsWith('t/') ? tile.promise : font.promise;
      },
      loadGlyphs: custom ? async requests => {
        calls.push(JSON.stringify(requests));
        return [await font.promise];
      } : undefined,
    });
    try {
      await session.submit({ style: labels, view: a });
      const preview = await session.render();
      assert.ok(preview?.isLoading);
      assert.ok(session.present(preview, () => {}));
      const shown = session.presented.getSnapshot();
      assert.deepEqual(calls, ['meta']);
      meta.resolve(tileJson);
      await nextTurn();
      assert.deepEqual(calls, ['meta', 't/3/4/4']);
      tile.resolve(point);
      await nextTurn();
      assert.deepEqual(calls, ['meta', 't/3/4/4', custom
        ? JSON.stringify([{ font: 'Test', codepoints: [65] }]) : 'fonts/Test/0-255.pbf']);
      assert.equal(session.presented.getSnapshot(), shown);
      const loading = await session.render();
      assert.ok(loading?.isLoading);
      assert.equal(loading.sequence, preview.sequence + 1);
      assert.equal(calls.length, 3, 'redraw joins the in-flight glyph request');
      const load = await symbolResources(createMapSession({ wasm }));
      font.resolve(await load('fonts/Test/0-255.pbf'));
      await nextTurn();
      const ready = await session.render();
      assert.ok(ready && !ready.isLoading);
      assert.equal(calls.length, 3);
      assert.equal(session.presented.getSnapshot(), shown);
      assert.ok(session.present(ready, () => {}));
      assert.ok(session.presented.getSnapshot()!.queryRenderedFeatures([32, 32]).features.length);
    } finally {
      session.dispose();
    }
  }

  // Publication can precede the next draw by many turns. Do not expand a
  // shared TileJSON response against the old camera in that interval.
  {
    const meta = Promise.withResolvers<Uint8Array>();
    const calls: string[] = [];
    const session = createMapSession({ wasm, loadResource: async url => {
      calls.push(url);
      return url === 'meta' ? meta.promise : point;
    } });
    try {
      const style: StyleSpecification = { ...tiles, sources: labels.sources };
      await session.submit({ style, view: a });
      await session.render();
      await session.submit({ style, view: b });
      meta.resolve(tileJson);
      await nextTurn();
      assert.deepEqual(calls, ['meta']);
      await session.render();
      await nextTurn();
      assert.deepEqual(calls, ['meta', 't/3/5/4']);
    } finally {
      session.dispose();
    }
  }
  // A failure between draws obeys manual retry. The next draw can join the
  // retry, and disposal still owns its cancellation.
  {
    const error = new Error('offline');
    const errors: unknown[] = [];
    const signals: AbortSignal[] = [];
    const session = createMapSession({
      wasm, retryPolicy: 'manual', onError: e => errors.push(e),
      loadResource: (url, signal) => {
        if (url === 'meta') return Promise.resolve(tileJson);
        signals.push(signal!);
        if (signals.length === 1) throw error;
        return new Promise(() => {});
      },
    });
    try {
      await session.submit({ style: labels, view: a });
      await session.render();
      await nextTurn();
      assert.deepEqual(errors, [error]);
      await session.render();
      assert.equal(signals.length, 1);
      assert.equal(session.retryFailed(), true);
      await session.render();
      await session.render();
      assert.equal(signals.length, 2);
      assert.equal(signals[1].aborted, false);
    } finally {
      session.dispose();
    }
    assert.equal(signals[1].aborted, true);
  }
  for (const mode of ['pan', 'back', 'parent', 'child', 'unrelated', 'failure'] as const) {
    const old = Promise.withResolvers<Uint8Array>();
    const fresh = Promise.withResolvers<Uint8Array>();
    let invalidations = 0;
    const errors: unknown[] = [];
    const loads: string[] = [];
    const r = await ContinuousRenderer.init(tiles, {
      wasm,
      onInvalidate: () => { invalidations++; },
      onError: error => errors.push(error),
      loadResource: url => {
        loads.push(url);
        return url === 't/3/4/4' ? old.promise : fresh.promise;
      },
    });
    const next = mode === 'parent' ? camera(4, 8, 8) : mode === 'child' ? { ...a, zoom: 1 }
      : mode === 'unrelated' ? camera(2, 0, 1) : b;
    assert.ok((await r.renderView(a)).isLoading);
    assert.ok((await r.renderView(next)).isLoading);
    if (mode === 'back') await r.renderView(a);
    if (mode === 'failure') old.reject(new Error('offscreen'));
    else old.resolve(point);
    await nextTurn();
    assert.equal(invalidations, Number(['back', 'parent', 'child'].includes(mode)), mode);
    assert.deepEqual(errors, []);
    if (mode === 'child') {
      const preview = await r.renderView(next);
      assert.ok(preview.isLoading);
      assert.deepEqual(centerPixel(preview.data, 64), [255, 0, 0, 255]);
    }
    fresh.resolve(point);
    await nextTurn();
    assert.equal(invalidations, mode === 'parent' || mode === 'child' ? 2 : 1, mode);
    if (mode === 'pan') {
      const cached = await r.renderView(a);
      assert.equal(cached.isLoading, false);
      assert.deepEqual(centerPixel(cached.data, 64), [255, 0, 0, 255]);
    }
    assert.equal(loads.length, 2);
    r.dispose();
  }

  // Once the current tile arrives even a pending parent is redundant.
  const parent = Promise.withResolvers<Uint8Array>();
  const child = Promise.withResolvers<Uint8Array>();
  const session = createMapSession({
    wasm, progressive: true,
    loadResource: url => url === 't/3/4/4' ? parent.promise : child.promise,
  });
  try {
    let notifications = 0;
    session.subscribe(() => { notifications++; });
    for (const view of [a, camera(4, 8, 8)]) {
      assert.equal((await session.submit({ style: tiles, view })).status, 'applied');
      assert.ok((await session.render())?.image.isLoading);
    }
    const before = notifications;
    child.resolve(point);
    await nextTurn();
    assert.equal(notifications, before + 1);
    const ready = await session.render();
    assert.ok(ready && !ready.image.isLoading);
    assert.deepEqual(centerPixel(ready.image.data, 64), [255, 0, 0, 255]);
    const settled = notifications;
    parent.resolve(point);
    await nextTurn();
    assert.equal(notifications, settled);
  } finally {
    session.dispose();
  }
}
console.log('ok: progressive tile notifications follow pans and zoom previews');

// 5a. The replacement keeps one URL and drops another. Both can fail before
// setStyle, between setStyle and the next frame, or after that frame.
{
  const remote: StyleSpecification = {
    ...polygonStyle, sources: { s: { type: 'geojson', data: 'shared' } },
  };
  const initial: StyleSpecification = {
    ...remote,
    sources: { ...remote.sources, old: { type: 'geojson', data: 'obsolete' } },
    layers: [...remote.layers, { id: 'old', type: 'fill', source: 'old' }],
  };
  for (const order of ['queued', 'before-redraw', 'after-redraw', 'restore', 'invalid'] as const) {
    for (const handled of [false, true]) {
      const obsolete = Promise.withResolvers<null>();
      const shared = Promise.withResolvers<null>();
      const errors: unknown[] = [];
      const loads: string[] = [];
      let invalidations = 0;
      const r = await ContinuousRenderer.init(initial, {
        wasm,
        onInvalidate: () => { invalidations++; },
        onError: handled ? error => errors.push(error) : undefined,
        loadResource: url => {
          loads.push(url);
          return url === 'shared' ? shared.promise : obsolete.promise;
        },
      });
      assert.equal((await r.renderView(view)).isLoading, true);
      if (order === 'invalid') {
        await assert.rejects(setStyle(r, { version: 8, sources: {} } as unknown as StyleSpecification), /layers array/);
      } else if (order !== 'queued') {
        if (order === 'restore') await setStyle(r, polygonStyle);
        await setStyle(r, remote);
        if (order === 'after-redraw' || order === 'restore') assert.equal((await r.renderView(view)).isLoading, true);
      }
      const oldError = new Error('obsolete failed');
      const sharedError = new Error('shared failed');
      obsolete.reject(oldError);
      await nextTurn();
      shared.reject(sharedError);
      await nextTurn();
      if (order === 'queued') await setStyle(r, remote);
      const both = order === 'queued' || order === 'invalid';
      assert.equal(invalidations, both ? 2 : 1);
      if (handled) {
        assert.deepEqual(errors, both ? [oldError, sharedError] : [sharedError]);
      } else {
        await assert.rejects(r.renderView(view), order === 'invalid' ? oldError : sharedError);
      }
      assert.deepEqual(loads.sort(), ['obsolete', 'shared']);
      await setStyle(r, polygonStyle);
      assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [255, 0, 0, 255]);
      r.dispose();
    }
  }
}
console.log('ok: progressive notifications follow the URLs kept by setStyle');

// 5b. A shared tile can arrive after replacement but before the next view.
{
  const style: StyleSpecification = {
    version: 8,
    sources: { v: { type: 'vector', tiles: ['t/{z}/{x}/{y}'] } },
    layers: [{ id: 'f', type: 'fill', source: 'v', 'source-layer': 'l' }],
  };
  const tile = Promise.withResolvers<Uint8Array<ArrayBuffer>>();
  let invalidations = 0;
  let loads = 0;
  const r = await ContinuousRenderer.init(style, {
    wasm,
    onInvalidate: () => { invalidations++; },
    loadResource: () => { loads++; return tile.promise; },
  });
  const camera = { ...view, zoom: 0 };
  assert.equal((await r.renderView(camera)).isLoading, true);
  await setStyle(r, { ...style, name: 'same tile' });
  tile.resolve(new Uint8Array([26, 5, 10, 1, 108, 120, 2]));
  await nextTurn();
  assert.equal(invalidations, 1);
  assert.equal((await r.renderView(camera)).isLoading, false);
  assert.equal(loads, 1);
  r.dispose();
}
console.log('ok: setStyle retains tiles arriving before the next progressive frame');

// 5c. Filter pending and queued glyph failures by URL after a successful edit.
{
  const style: StyleSpecification = {
    version: 8, glyphs: 'fonts/{fontstack}/{range}.pbf',
    sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': 'blue' } },
      { id: 'label', type: 'symbol', source: 'p', layout: { 'text-field': 'A', 'text-font': ['Test'] } },
    ],
  };
  const hide: LayerEdit = { type: 'layout', id: 'label', property: 'visibility', value: 'none' };
  const color: LayerEdit = { type: 'paint', id: 'label', property: 'text-color', value: 'red' };
  const cases: [string, boolean, (r: ContinuousRenderer) => Promise<void>][] = [
    ['hide', false, r => editLayers(r, [color, hide])],
    ['zoom', false, r => setLayerZoomRange(r, 'label', 3, 10)],
    ['filter', false, r => setFilter(r, 'label', false)],
    ['new range', false, r => setLayoutProperty(r, 'label', 'text-field', '東')],
    ['same range', true, r => setLayoutProperty(r, 'label', 'text-field', 'B')],
    ['paint', true, r => editLayers(r, [color])],
    ['rejected', true, r => assert.rejects(editLayers(r, [
      hide, { type: 'paint', id: 'label', property: 'text-opacity', value: -1 },
    ]))],
  ];
  for (const [name, keep, edit] of cases) {
    for (const timing of ['queued', 'late', 'handled'] as const) {
      const pending = Promise.withResolvers<null>();
      const failure = new Error(name);
      const urls: string[] = [];
      const errors: unknown[] = [];
      let notices = 0;
      const r = await ContinuousRenderer.init(style, {
        wasm, onInvalidate: () => { notices++; },
        onError: timing === 'handled' ? err => errors.push(err) : undefined,
        loadResource: async url => { urls.push(url); return urls.length === 1 ? pending.promise : null; },
      });
      assert.equal((await r.renderView(view)).isLoading, true);
      if (timing !== 'queued') await edit(r);
      pending.reject(failure);
      await nextTurn();
      if (timing === 'queued') await edit(r);
      assert.deepEqual(urls, ['fonts/Test/0-255.pbf'], name);
      assert.equal(notices, timing === 'queued' || keep ? 1 : 0, name);
      if (timing === 'handled') {
        assert.deepEqual(errors, keep ? [failure] : [], name);
      } else if (keep) {
        await assert.rejects(r.renderView(view), failure);
      } else {
        const frame = await r.renderView(view);
        assert.deepEqual(centerPixel(frame.data, 64), [0, 0, 255, 255]);
        assert.equal(frame.isLoading, name === 'new range', name);
        if (frame.isLoading) assert.deepEqual(urls, ['fonts/Test/0-255.pbf', 'fonts/Test/26368-26623.pbf']);
      }
      r.dispose();
    }
  }

  // Count resource scans while the first glyph download is in flight.
  const pending = Promise.withResolvers<null>();
  let scans = 0;
  const instantiate = WebAssembly.instantiate;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    const needs = exports.renderer_needs as (handle: number) => number;
    return { exports: {
      ...exports,
      renderer_needs(handle: number) { scans++; return needs(handle); },
    } };
  });
  const r = await ContinuousRenderer.init(style, {
    wasm, onInvalidate: () => {}, loadResource: () => pending.promise,
  }).finally(() => spy.mock.restore());
  assert.equal((await r.renderView(view)).isLoading, true);
  const initial = scans;
  await editLayers(r, [color, { type: 'paint', id: 'label', property: 'text-opacity', value: 0.5 }]);
  await setPaintProperty(r, 'label', 'text-color', null);
  assert.equal(scans, initial, 'scalar paint edits reuse pending requests');
  await setPaintProperty(r, 'label', 'text-color', ['case', ['has', 'kind'], 'red', 'blue']);
  assert.equal(scans, initial + 1, 'expressions may require additional tile attributes');
  await editLayers(r, [color, hide]);
  assert.equal((await r.renderView(view)).isLoading, false);
  pending.reject(new Error('hidden glyph'));
  await nextTurn();
  assert.equal((await r.renderView(view)).isLoading, false);
  r.dispose();
}
console.log('ok: layer edits suppress only obsolete progressive glyph errors');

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

// 7. Skip redundant globalState WASM crossings when unchanged across renders.
{
  const stateStyle: StyleSpecification = {
    version: 8,
    state: { tint: { default: '#ff0000' } },
    sources: {
      s: {
        type: 'geojson',
        data: {
          type: 'Feature',
          id: 1,
          properties: {},
          geometry: { type: 'Polygon', coordinates: [[[-40, -40], [40, -40], [40, 40], [-40, 40], [-40, -40]]] },
        },
      },
    },
    layers: [{
      id: 'fill',
      type: 'fill',
      source: 's',
      paint: { 'fill-color': ['global-state', 'tint'] },
    }],
  };
  let globalCalls = 0;
  const instantiate = WebAssembly.instantiate;
  const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const { exports } = await instantiate(module, imports);
    const setGlobal = exports.renderer_set_global_state as (h: number, p: number, l: number) => number;
    return { exports: {
      ...exports,
      renderer_set_global_state(h: number, p: number, l: number) { globalCalls++; return setGlobal(h, p, l); },
    } };
  });
  const r = await MapRenderer.init(stateStyle, { wasm, cache: { ttlMs: Infinity } })
    .finally(() => spy.mock.restore());
  try {
    // Default null state makes zero globalState crossings.
    assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [255, 0, 0, 255]);
    assert.equal(globalCalls, 0);

    // Fresh equal globalState objects across sequential renders cross WASM once.
    assert.deepEqual(centerPixel((await r.renderView(view, { globalState: { tint: '#00ff00' } })).data, 64), [0, 255, 0, 255]);
    assert.deepEqual(centerPixel((await r.renderView(view, { globalState: { tint: '#00ff00' } })).data, 64), [0, 255, 0, 255]);
    assert.equal(globalCalls, 1);

    // Replacing the style clears the cached marker so the next render re-syncs cleanly.
    await setStyle(r, structuredClone(stateStyle));
    assert.deepEqual(centerPixel((await r.renderView(view, { globalState: { tint: '#00ff00' } })).data, 64), [0, 255, 0, 255]);
    assert.equal(globalCalls, 2);

    // Clearing back to defaults sends null once and skips repeats.
    assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [255, 0, 0, 255]);
    assert.deepEqual(centerPixel((await r.renderView(view)).data, 64), [255, 0, 0, 255]);
    assert.equal(globalCalls, 3);
  } finally {
    r.dispose();
  }
}
console.log('ok: unchanged globalState skips redundant WASM crossings');
