// End-to-end WorkerMapSession proxy tests over MessageChannel with real Wasm rendering.
// Run: node tests/worker-session.ts
import assert from 'node:assert/strict';
import { checkProjectedSession } from './projected-session.ts';
import { readFileSync } from 'node:fs';
import {
  FeatureSet, MapRenderer, createMapSession, getFrameUpdate,
  type MapOverlay, type ResourceFailure, type StyleSpecification, type View,
} from '../src/index.ts';
import {
  createCanvasPresenter, createWorkerSession, serveWorkerSession, type WorkerPresentedMap,
} from '../src/browser-entry.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, () => createMapSession({ wasm, queryable: true, progressive: false }));
  try {
    await checkProjectedSession(createWorkerSession(port1, { wasm }), style => MapRenderer.init(style, { wasm }));
  } finally {
    stop();
    port1.close();
    port2.close();
  }
}

const degree = 360 / (512 * 2 ** 12);
const dotStyle = (x: number, color = '#70eece', id = 1): StyleSpecification => ({
  version: 8,
  sources: {
    point: {
      type: 'geojson',
      data: {
        type: 'Feature',
        id,
        properties: { name: `p-${id}` },
        geometry: { type: 'Point', coordinates: [x * degree, 0] },
      },
    },
  },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ea7437' } },
    { id: 'marker', type: 'circle', source: 'point', paint: { 'circle-color': color, 'circle-radius': 10 } },
  ],
});

const view: View = { center: [0, 0], zoom: 12, width: 128, height: 64, margin: 0 };

// Mixed edits and undo must produce the same picture and picks as a fresh GeoJSON source.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, () => createMapSession({ wasm, queryable: true, progressive: false }));
  const worker = createWorkerSession(port1);
  const point = (id: number, x: number) => ({
    type: 'Feature' as const, id, properties: { name: String(id) },
    geometry: { type: 'Point' as const, coordinates: [x * degree, 0] },
  });
  const base = FeatureSet.from(Array.from({ length: 600 }, (_, id) => point(id, id === 1 ? 0 : id === 400 ? 36 : 300)));
  const moved = base.patch({ remove: [1], upsert: [point(400, -36), point(600, 0)] });
  try {
    for (const [set, center] of [[base, 1], [moved, 600], [base, 1]] as const) {
      const style = dotStyle(0);
      style.sources.point = { type: 'geojson', data: set.data };
      assert.equal((await worker.submit({ style, view })).status, 'applied');
      const frame = await worker.render();
      assert.ok(frame);
      const fresh = await MapRenderer.init(JSON.parse(JSON.stringify(style)), { wasm });
      try {
        assert.deepEqual(frame.image.data, (await fresh.renderView(view)).data);
      } finally {
        fresh.dispose();
      }
      assert(worker.present(frame, () => {}));
      const shown = worker.presented.getSnapshot()!;
      const hits = await shown.queryRenderedFeatures([64, 32]);
      assert.deepEqual(hits.features.map(feature => feature.id), [center]);
    }
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// 1. Byte-exact rendering, dirty-rect FrameUpdate preservation, Symbol sourceVersions,
//    synchronous presentation and coordinates, and async queryRenderedFeatures over MessageChannel.
{
  const { port1, port2 } = new MessageChannel();
  const direct = createMapSession({ wasm, queryable: true, cache: { ttlMs: Infinity } });
  const stopServer = serveWorkerSession(port2, ({ loadResource, onError }) =>
    createMapSession({ wasm, queryable: true, loadResource, onError, cache: { ttlMs: Infinity } }),
  );
  const worker = createWorkerSession(port1);

  const observed: (WorkerPresentedMap | undefined)[] = [];
  const unsubPresented = worker.presented.subscribe(m => observed.push(m));
  let invalidations = 0;
  const unsubInv = worker.subscribe(() => { invalidations++; });

  const puts: { dirty?: [number, number, number, number] }[] = [];
  const fakeCanvas = {
    width: 0,
    height: 0,
    getContext: () => ({
      putImageData(_img: ImageData, _dx: number, _dy: number, sx?: number, sy?: number, sw?: number, sh?: number) {
        puts.push(sx !== undefined ? { dirty: [sx, sy!, sw!, sh!] } : {});
      },
    }),
    addEventListener() {},
    removeEventListener() {},
  } as unknown as HTMLCanvasElement;
  const presenter = createCanvasPresenter(fakeCanvas);

  try {
    // Initial submission with a Symbol revision token (must cross postMessage cleanly).
    const sym1 = Symbol('v1');
    const s0 = dotStyle(0, '#70eece', 101);
    assert.equal((await direct.submit({ style: s0, view, sourceVersions: { point: sym1 } })).status, 'applied');
    const out1 = await worker.submit({ style: s0, view, sourceVersions: { point: sym1 } });
    assert.equal(out1.status, 'applied');

    const df0 = await direct.render();
    const wf0 = await worker.render();
    assert.ok(df0 && wf0);
    assert.deepEqual(wf0.image.data, df0.image.data);
    assert.equal(await wf0.readImage(), wf0.image);

    assert.equal(direct.present(df0, () => {}), true);
    assert.equal(worker.present(wf0, presenter.draw), true);
    assert.equal(puts.length, 1);
    assert.equal(puts[0].dirty, undefined);

    // Presented map queries match the direct session.
    const dMap0 = direct.presented.getSnapshot()!;
    const wMap0 = worker.presented.getSnapshot()!;
    assert.equal(wMap0.revision, wf0.revision);
    assert.equal(wMap0.sequence, wf0.sequence);
    assert.deepEqual(wMap0.project([0, 0]), dMap0.project([0, 0]));
    assert.deepEqual(wMap0.unproject([64, 32]), dMap0.unproject([64, 32]));
    assert.deepEqual([wMap0.attributions, wMap0.isLoading], [dMap0.attributions, dMap0.isLoading]);
    const dHits0 = dMap0.queryRenderedFeatures([64, 32]);
    const wHits0 = await wMap0.queryRenderedFeatures([64, 32]);
    assert.equal(wHits0.features.length, 1);
    assert.deepEqual(wHits0.features.map(f => f.id), dHits0.features.map(f => f.id));

    // Second render: first edit establishes retained base; third render hits dirty-rect patch over MessageChannel!
    const sym2 = Symbol('v2');
    const s1 = dotStyle(10, '#70eece', 101);
    assert.equal((await direct.submit({ style: s1, view, sourceVersions: { point: sym2 } })).status, 'applied');
    assert.equal((await worker.submit({ style: s1, view, sourceVersions: { point: sym2 } })).status, 'applied');
    const df1 = await direct.render();
    const wf1 = await worker.render();
    assert.ok(df1 && wf1);
    assert.deepEqual(wf1.image.data, df1.image.data);
    const u1 = getFrameUpdate(wf1.image);
    assert.ok(u1 && u1.previous === undefined);
    assert.equal(direct.present(df1, () => {}), true);
    assert.equal(worker.present(wf1, presenter.draw), true);

    const sym3 = Symbol('v3');
    const s2 = dotStyle(20, '#70eece', 101);
    assert.equal((await direct.submit({ style: s2, view, sourceVersions: { point: sym3 } })).status, 'applied');
    assert.equal((await worker.submit({ style: s2, view, sourceVersions: { point: sym3 } })).status, 'applied');
    const df2 = await direct.render();
    const wf2 = await worker.render();
    assert.ok(df2 && wf2);
    assert.deepEqual(wf2.image.data, df2.image.data);
    const u2 = getFrameUpdate(wf2.image);
    assert.ok(u2 && u2.previous === u1.token && u2.rects.length > 0);
    assert.equal(direct.present(df2, () => {}), true);
    assert.equal(worker.present(wf2, presenter.draw), true);
    assert.ok(puts[2].dirty !== undefined, 'createCanvasPresenter should patch dirty rects across worker boundary');

    // An old presented map rejects queries after replacement. Its coordinates stay usable, as in a MapSession.
    await assert.rejects(() => wMap0.queryRenderedFeatures([64, 32]), /no longer active/);
    assert.deepEqual(wMap0.project([0, 0]), dMap0.project([0, 0]));

    // Stale frame cannot be presented; commit is not invoked.
    let staleCalled = false;
    assert.equal(worker.presentFrame(wf1, () => { staleCalled = true; }), false);
    assert.equal(staleCalled, false);

    // Failed commit leaves the previous presentation intact.
    const sym4 = Symbol('v4');
    const s3 = dotStyle(-20, '#2244ff', 101);
    assert.equal((await worker.submit({ style: s3, view, sourceVersions: { point: sym4 } })).status, 'applied');
    const wf3 = await worker.render();
    assert.ok(wf3);
    const beforeThrow = worker.presented.getSnapshot();
    assert.throws(() => worker.presentFrame(wf3, () => { throw new Error('upload-failed'); }), /upload-failed/);
    assert.equal(worker.presented.getSnapshot(), beforeThrow);

    // Presenting again after a failed commit succeeds and updates the displayed frame.
    assert.equal(worker.present(wf3, presenter.draw), true);
    const wMap3 = worker.presented.getSnapshot()!;
    assert.equal(wMap3.sequence, wf3.sequence);
    const hitsAtNew = await wMap3.queryRenderedFeatures([64 - 20, 32]);
    assert.equal(hitsAtNew.features.length, 1);
    assert.equal(hitsAtNew.features[0].id, 101);

    // Worker frames explicitly reject image encoding instead of detaching or returning garbage.
    await assert.rejects(() => wf3.image.toPng(), /not supported/);

    assert.ok(observed.length >= 4);
    assert.ok(invalidations >= 1);
  } finally {
    unsubPresented();
    unsubInv();
    presenter.dispose();
    worker.dispose();
    stopServer();
    direct.dispose();
    port1.close();
    port2.close();
  }
}

// View proposals stay exact across the worker boundary. Picking and projection
// follow the displayed pixels until the final draw without a hint.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, queryable: true }));
  const worker = createWorkerSession(port1);
  const style = dotStyle(0);
  try {
    await worker.submit({ style, view });
    assert.ok(worker.present((await worker.render(0))!, () => {}));
    for (const x of [1.4, 3.4]) {
      const moved: View = { ...view, center: [x * degree, 0] };
      await worker.submit({ style, view: moved });
      const frame = (await worker.render(0, { panOrigin: view }))!;
      assert.ok(worker.present(frame, () => {}));
      const map = worker.presented.getSnapshot()!;
      assert.deepEqual(map.view.center, moved.center);
      const point = map.project(view.center)!;
      assert.ok(Math.abs(point[0] - (64 - Math.round(x))) < 1e-6);
      assert.equal((await map.queryRenderedFeatures(point)).features[0].id, 1);
      if (x > 2) assert.equal(getFrameUpdate(frame.image)?.dx, -2);
    }
    const final = (await worker.render(0))!;
    assert.ok(worker.present(final, () => {}));
    const point = worker.presented.getSnapshot()!.project(view.center)!;
    assert.ok(Math.abs(point[0] - (64 - 3.4)) < 1e-6);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// Reactive state arrives as nested proxies, which structured clone refuses. Functions still cannot be sent.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, queryable: true }));
  const worker = createWorkerSession(port1);
  const reactive = <T extends object>(value: T): T => new Proxy(value, {
    get(target, key) {
      const field = Reflect.get(target, key);
      return field && typeof field === 'object' ? reactive(field) : field;
    },
  });
  try {
    assert.equal((await worker.submit(reactive({ style: dotStyle(0), view }))).status, 'applied');
    // Drawing makes the proxy capture later submissions instead of posting them.
    const drawing = worker.render(0);
    const moved = worker.submit(reactive({ style: dotStyle(0), view: { ...view, zoom: 1 } }));
    const frame = (await drawing)!;
    assert.equal((await moved).status, 'applied');
    assert.ok(frame.image.data.length);
    assert.ok(worker.present((await worker.render(0))!, () => {}));
    const map = worker.presented.getSnapshot()!;
    assert.equal((await map.queryRenderedFeatures(reactive([64, 32]))).features.length, 1);
    await assert.rejects(worker.submit({ style: { ...dotStyle(0), metadata: { f() {} } }, view }), /could not be cloned/);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// Resources that the worker could not read reach the host, which warns by default.
for (const explicit of [true, false]) {
  const { port1, port2 } = new MessageChannel();
  const stopServer = serveWorkerSession(port2, context => createMapSession({ ...context, wasm, progressive: false }));
  const failures: ResourceFailure[] = [];
  const warnings: unknown[] = [];
  const { warn } = console;
  console.warn = message => warnings.push(message);
  const worker = createWorkerSession(port1, {
    loadResource: async () => new TextEncoder().encode('<!doctype html>'),
    ...(explicit && { onResourceError: failure => failures.push(failure) }),
  });
  try {
    const style: StyleSpecification = {
      version: 8, sources: { g: { type: 'geojson', data: 'g.json' } }, layers: [{ id: 'g', type: 'circle', source: 'g' }],
    };
    await worker.submit({ style, view });
    assert.ok(await worker.render());
    const message = 'Could not read GeoJSON g.json: the response is an HTML or XML document';
    assert.deepEqual(failures, explicit ? [{ url: 'g.json', kind: 'geojson', message }] : []);
    assert.deepEqual(warnings, explicit ? [] : [message]);
  } finally {
    console.warn = warn;
    worker.dispose();
    stopServer();
    port1.close();
    port2.close();
  }
}

// 2. Host loadResource bridge + cancellation on disposal.
{
  const { port1, port2 } = new MessageChannel();
  const fetched: string[] = [];
  let cached: ArrayBuffer | undefined;
  let aborted = false;
  let releasePending: (() => void) | undefined;

  const stopServer = serveWorkerSession(port2, ({ loadResource, onError }) =>
    createMapSession({ wasm, loadResource, onError, progressive: false }),
  );
  const worker = createWorkerSession(port1, {
    loadResource(url, signal) {
      fetched.push(url);
      if (url === 'https://example.test/invalid.geojson') return Promise.resolve(() => {}) as never;
      if (url === 'https://example.test/data.geojson' || url === 'https://example.test/buffer.geojson') {
        const bytes = new TextEncoder().encode(JSON.stringify({
          type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [0, 0] },
        }));
        if (url.endsWith('/buffer.geojson')) {
          cached = bytes.buffer;
          return Promise.resolve(cached);
        }
        return Promise.resolve(bytes);
      }
      return new Promise((_resolve, reject) => {
        signal?.addEventListener('abort', () => { aborted = true; reject(new Error('aborted')); }, { once: true });
        releasePending = () => reject(new Error('late'));
      });
    },
  });

  try {
    const remoteStyle = (url: string): StyleSpecification => ({
      version: 8,
      sources: { remote: { type: 'geojson', data: url } },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#112233' } },
        { id: 'pts', type: 'circle', source: 'remote', paint: { 'circle-color': '#ffffff', 'circle-radius': 6 } },
      ],
    });
    assert.equal((await worker.submit({ style: remoteStyle('https://example.test/data.geojson'), view })).status, 'applied');
    const frame = await worker.render();
    assert.ok(frame);
    assert.deepEqual(fetched, ['https://example.test/data.geojson']);

    assert.equal((await worker.submit({ style: remoteStyle('https://example.test/buffer.geojson'), view })).status, 'applied');
    const buffered = await worker.render();
    assert.ok(buffered);
    assert.deepEqual(buffered.image.data, frame.image.data);
    assert.ok(cached && cached.byteLength > 0, 'the host retains its ArrayBuffer');

    assert.equal((await worker.submit({ style: remoteStyle('https://example.test/invalid.geojson'), view })).status, 'applied');
    await assert.rejects(() => worker.render(), /loadResource must resolve/);

    // Start a render against a hanging URL, then dispose the worker session: the host loader signal aborts.
    assert.equal((await worker.submit({ style: remoteStyle('https://example.test/hang.geojson'), view })).status, 'applied');
    const hanging = worker.render();
    await new Promise(r => setTimeout(r, 20));
    assert.ok(fetched.includes('https://example.test/hang.geojson'));
    worker.dispose();
    await assert.rejects(() => hanging, /disposed/i);
    assert.equal(aborted, true, 'disposing worker session must abort in-flight host loadResource calls');
    assert.equal(worker.presented.getSnapshot(), undefined);
    assert.equal((await worker.submit({ style: dotStyle(0), view })).status, 'disposed');
  } finally {
    releasePending?.();
    worker.dispose();
    stopServer();
    port1.close();
    port2.close();
  }
}

// The worker may have applied a submission before its reply reaches the host.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, queryable: true }));
  const worker = createWorkerSession(port1);
  const first = { style: dotStyle(0), view };
  const next = { style: dotStyle(20), view };
  // Submissions right after a draw wait for its frame. Let that pass, so that they are sent at once.
  const sent = () => new Promise(resolve => { setTimeout(resolve, 5); });
  try {
    await worker.submit(first);
    const frame = (await worker.render())!;
    await sent();
    const pending = worker.submit(next);
    assert.equal(worker.presentFrame(frame, () => assert.fail('unconfirmed revision')), false);
    await pending;
    assert.equal(worker.presented.getSnapshot(), undefined);
    const current = (await worker.render())!;
    await sent();
    let wakes = 0;
    worker.subscribe(() => { wakes++; });
    for (const candidate of [next, { ...next, view: { ...view, width: -1 } }]) {
      const before = wakes;
      const result = worker.submit(candidate);
      assert.equal(worker.presentFrame(current, () => assert.fail('await the reply')), false);
      assert.equal((await result).status, candidate === next ? 'unchanged' : 'rejected');
      assert.equal(wakes, before + 1);
    }
    let submitted: ReturnType<typeof worker.submit> | undefined;
    assert.ok(worker.presentFrame(current, () => { submitted = worker.submit(first); }));
    await submitted;
    const shown = worker.presented.getSnapshot()!;
    assert.deepEqual(shown.project([0, 0]), [64, 32]);
    assert.equal((await shown.queryRenderedFeatures([84, 32])).features.length, 1);

    const off = worker.presented.subscribe(map => {
      if (map && map !== shown) throw new Error('observer failed');
    });
    let observed;
    worker.presented.subscribe(map => { observed = map; });
    const latest = (await worker.render())!;
    assert.throws(() => worker.presentFrame(latest, () => {}), /observer failed/);
    assert.equal(observed, worker.presented.getSnapshot());
    off();

    const retry = (await worker.render())!;
    const beforeThrow = worker.presented.getSnapshot()!;
    assert.throws(() => worker.presentFrame(retry, () => {
      submitted = worker.submit(next);
      throw new Error('draw failed');
    }), /draw failed/);
    assert.equal((await submitted!).status, 'applied');
    assert.equal(worker.presented.getSnapshot(), beforeThrow);
    assert.equal((await beforeThrow.queryRenderedFeatures([64, 32])).features.length, 1);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// Submissions made during a draw wait until its frame was shown, so a fast drag cannot starve the display.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, queryable: true }));
  const worker = createWorkerSession(port1);
  const style = dotStyle(0);
  const at = (x: number) => ({ style, view: { ...view, zoom: 0, center: [x, 0] as [number, number] } });
  try {
    await worker.submit(at(0));
    const submitted = [];
    for (let i = 1; i <= 5; i++) {
      const drawing = worker.render();
      const moving = at(i);
      submitted.push(worker.submit(moving));
      moving.view.center[0] = 50; // The declaration is captured by submit().
      const frame = (await drawing)!;
      assert.ok(worker.present(frame, () => {}), `frame ${i} is shown`);
      assert.equal(frame.view.center[0], i - 1);
      const shown = worker.presented.getSnapshot()!;
      assert.equal((await shown.queryRenderedFeatures()).features.length, 1, 'the worker shows the same frame');
    }
    for (const outcome of await Promise.all(submitted)) assert.equal(outcome.status, 'applied');

    // A render that follows a submission draws it, and a frame that is never presented does not hold others back.
    const early = worker.render();
    const last = worker.submit(at(7));
    const late = (await worker.render())!;
    await early;
    assert.equal(late.view.center[0], 7);
    assert.equal((await last).status, 'applied');
    await worker.render();
    assert.equal((await worker.submit(at(8))).status, 'applied');

    // Disposal settles held submissions too.
    const unfinished = worker.render().catch(() => {});
    const dropped = [9, 10].map(x => worker.submit(at(x)));
    worker.dispose();
    assert.deepEqual(await Promise.all(dropped), [{ status: 'disposed' }, { status: 'disposed' }]);
    await unfinished;
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// A burst during a draw has one publication per camera run. Capture even mutable
// declarations at submit time, and never let a bad view discard a valid one.
for (const immutable of [false, true]) {
  const { port1, port2 } = new MessageChannel();
  const session = createMapSession({ wasm, immutable });
  let calls = 0;
  const stop = serveWorkerSession(port2, { ...session, submit(snapshot) {
    calls++;
    return session.submit(snapshot);
  } });
  const worker = createWorkerSession(port1, { immutable });
  const style = { ...dotStyle(0), transition: { duration: 0 } };
  const at = (x: number) => ({ style, view: { ...view, center: [x * degree, 0] as [number, number] } });
  try {
    await worker.submit(at(0));
    const drawing = worker.render();
    const moves = Array.from({ length: 16 }, (_, i) => worker.submit(at(i + 1)));
    const frame = (await drawing)!;
    assert.ok(worker.present(frame, () => {}));
    const results = await Promise.all(moves);
    assert.equal(calls, 2);
    assert.ok(results.slice(0, -1).every(result => result.status === 'superseded'));
    assert.equal(results.at(-1)?.status, 'applied');
    const next = worker.render();
    const good = worker.submit(at(17));
    const bad = worker.submit({ style, view: { ...view, width: 0 } });
    const shown = (await next)!;
    assert.equal(shown.view.center[0], 16 * degree);
    assert.ok(worker.present(shown, () => {}));
    assert.equal((await good).status, 'applied');
    assert.equal((await bad).status, 'rejected');
    const last = worker.render();
    const first = worker.submit(at(18));
    const changed = immutable ? { ...dotStyle(0, '#0000ff'), transition: { duration: 0 } } : style;
    if (!immutable) changed.layers[1] = dotStyle(0, '#0000ff').layers[1];
    const second = worker.submit({ ...at(19), style: changed });
    const final = worker.submit({ ...at(20), style: changed });
    if (!immutable) changed.layers.length = 0;
    const valid = (await last)!;
    assert.equal(valid.view.center[0], 17 * degree);
    assert.ok(worker.present(valid, () => {}));
    assert.deepEqual((await Promise.all([first, second, final])).map(r => r.status),
      ['applied', 'superseded', 'applied']);
    const blue = (await worker.render())!;
    assert.equal(blue.view.center[0], 20 * degree);
    const offset = (32 * 128 + 44) * 4;
    assert.deepEqual([...blue.image.data.slice(offset, offset + 4)], [0, 0, 255, 255]);

    // The worker still validates a shared declaration. Earlier callers must
    // see its rejection too. A capture error leaves the last good move intact.
    const invalid = dotStyle(0);
    invalid.layers.push(invalid.layers[0]);
    const rejected = [21, 22].map(x => worker.submit({ ...at(x), style: invalid }));
    const moved = worker.submit({ ...at(23), style: changed });
    const nonfinite = worker.submit({ ...at(24), style: { ...changed, zoom: NaN } });
    assert.ok(worker.present(blue, () => {}));
    assert.deepEqual((await Promise.all([...rejected, moved, nonfinite])).map(r => r.status),
      ['rejected', 'rejected', 'applied', 'rejected']);
    assert.equal((await worker.render())!.view.center[0], 23 * degree);

    const token = Symbol();
    const versioned = (x: number, point = token) =>
      worker.submit({ ...at(x), style: changed, sourceVersions: { point } });
    await versioned(24);
    const drawingAgain = worker.render();
    const versions = [versioned(25), versioned(26), versioned(27, Symbol())];
    assert.ok(worker.present((await drawingAgain)!, () => {}));
    assert.deepEqual((await Promise.all(versions)).map(r => r.status), ['superseded', 'applied', 'applied']);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// A redraw of an already displayed position may give way to a new camera.
// Check message order without relying on the worker's download timeout.
// The standalone Wasm build must work even when interruption is requested.
for (const interruptible of [false, true]) {
  const { port1, port2 } = new MessageChannel();
  const session = createMapSession({ wasm, queryable: true });
  const events: string[] = [];
  const stop = serveWorkerSession(port2, {
    ...session,
    submit(snapshot) { events.push('submit'); return session.submit(snapshot); },
  });
  const worker = createWorkerSession(port1, { interruptible });
  const style = dotStyle(0);
  const marker = () => new Promise<void>(resolve => {
    const receive = (event: MessageEvent) => {
      if (event.data !== 'marker') return;
      port2.removeEventListener('message', receive);
      events.push('marker');
      resolve();
    };
    port2.addEventListener('message', receive);
    port1.postMessage('marker');
  });
  try {
    await worker.submit({ style, view });
    assert.ok(worker.present((await worker.render())!, () => {}));
    const shown = worker.presented.getSnapshot()!;
    events.length = 0;
    const wakes: (number | undefined)[] = [];
    worker.subscribe(revision => { wakes.push(revision); });
    const refresh = worker.render();
    const next = worker.submit({ style, view: { ...view, center: [20 * degree, 0] } });
    const stale = await refresh;
    if (stale) assert.equal(worker.present(stale, () => assert.fail('obsolete refresh')), false);
    await marker();
    assert.deepEqual(events.slice(0, 2), ['submit', 'marker']);
    assert.equal((await next).status, 'applied');
    assert.deepEqual(wakes, [shown.revision + 1], 'publication already scheduled the replacement');
    assert.equal(worker.presented.getSnapshot(), shown);
    assert.equal((await shown.queryRenderedFeatures([64, 32])).features.length, 1);
    const fresh = (await worker.render())!;
    assert.ok(worker.present(fresh, () => {}));
    assert.equal(fresh.view.center[0], 20 * degree);

    // Even repeated invalid submissions must allow the retry to be shown.
    const bad = { style, view: { ...view, width: 0 } };
    wakes.length = 0;
    const redraw = worker.render();
    const rejected = worker.submit(bad);
    assert.equal(worker.present((await redraw)!, () => assert.fail('unconfirmed input')), false);
    assert.equal((await rejected).status, 'rejected');
    assert.deepEqual(wakes, [undefined], 'retry when no new revision was published');
    const retry = worker.render();
    const again = worker.submit(bad);
    assert.ok(worker.present((await retry)!, () => {}));
    assert.equal((await again).status, 'rejected');
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// A draw that waits for a download does not hold submissions back.
{
  const { port1, port2 } = new MessageChannel();
  let asked!: () => void;
  const waiting = new Promise<void>(resolve => { asked = resolve; });
  const stop = serveWorkerSession(port2, createMapSession({
    wasm, progressive: false, loadResource: () => { asked(); return new Promise(() => {}); },
  }));
  const worker = createWorkerSession(port1);
  try {
    await worker.submit({
      style: { version: 8, sources: { p: { type: 'geojson', data: 'https://example.com/p.json' } }, layers: [{ id: 'p', type: 'circle', source: 'p' }] },
      view,
    });
    const blocked = worker.render();
    await waiting;
    assert.equal((await worker.submit({ style: dotStyle(0), view })).status, 'applied');
    assert.equal(await blocked, undefined);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// Measure source reads at the structured clone boundary, not just inside Wasm.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, overlayErrorPolicy: 'retain-last-valid' }));
  const worker = createWorkerSession(port1);
  let reads = 0;
  function counted(x: number) {
    const style = dotStyle(x);
    const source = style.sources.point;
    assert.ok(source.type === 'geojson');
    const data = source.data;
    Object.defineProperty(source, 'data', { enumerable: true, get() { reads++; return data; } });
    return style;
  }
  const token = Symbol('v1');
  const sourceVersions = { point: token };
  const snapshot = (x: number) => ({ style: counted(x), view, sourceVersions });
  const overlay = (scope: string, x: number) => ({ scope, style: counted(x), sourceVersions });
  try {
    await worker.submit(snapshot(0));
    assert.equal(reads, 1);
    const result = await worker.submit({ ...snapshot(0), overlays: [overlay('a', 10), overlay('b', 20)] });
    assert.equal(result.status, 'applied');
    assert.equal(reads, 3, 'only the new scopes cross the port');
    const reordered = { ...snapshot(0), overlays: [overlay('b', 20), overlay('a', 10)] };
    await worker.submit(reordered);
    assert.equal(reads, 3, 'same tokens follow scopes');
    const pans = [1, 2, 3].map(lng => worker.submit({ ...reordered, view: { ...view, center: [lng, 0] } }));
    await Promise.all(pans);
    assert.equal(reads, 3, 'rapid pans can share the last confirmed sources');
    const rejected = await worker.submit({ ...snapshot(10), sourceVersions: { point: 2 }, view: { ...view, width: -1 } });
    assert.equal(rejected.status, 'rejected');
    await worker.submit({ ...snapshot(10), sourceVersions: { point: 2 } });
    assert.equal(reads, 5, 'a rejected token cannot vouch for data');
    await worker.submit({ style: counted(20), view });
    await worker.submit({ ...snapshot(20), sourceVersions: { point: 2 } });
    assert.equal(reads, 7, 'omitting a token breaks reuse');
    const removed = worker.submit({ style: { version: 8, sources: {}, layers: [] }, view });
    const restored = worker.submit({ ...snapshot(-20), sourceVersions: { point: 2 } });
    await Promise.all([removed, restored]);
    assert.equal(reads, 8, 'a pending removal breaks reuse');
    const frame = (await worker.render())!;
    const red = (x: number) => frame.image.data[(32 * 128 + x) * 4];
    assert.equal(red(44), 0x70);
    assert.equal(red(84), 0xea);

    const invalid = overlay('pins', 10);
    invalid.style.layers = [{ id: 'marker', type: 'circle', source: 'point', paint: { 'circle-radius': -1 } }];
    const base = { style: { version: 8 as const, sources: {}, layers: [] }, view };
    const failure = await worker.submit({ ...base, overlays: [invalid] });
    assert.ok(failure.status === 'applied' && failure.diagnostics[0]?.recovery === 'omitted');
    const repaired = await worker.submit({ ...base, overlays: [overlay('pins', 10)] });
    assert.ok(repaired.status === 'applied' && !repaired.diagnostics.length);
    assert.equal(reads, 9, 'a repaired overlay can reuse its own captured source');
    const fixed = (await worker.render())!;
    assert.equal(fixed.image.data[(32 * 128 + 74) * 4], 0x70);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// 5. Source queries, cluster inspection, stale-frame rejection, and retryFailed() over MessageChannel.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, queryable: true, cache: { ttlMs: Infinity } }));
  const worker = createWorkerSession(port1);
  try {
    const style: StyleSpecification = {
      version: 8,
      sources: {
        clusters: {
          type: 'geojson',
          cluster: true,
          clusterMaxZoom: 14,
          clusterRadius: 50,
          clusterProperties: { sum: ['+', ['get', 'w']] },
          data: {
            type: 'FeatureCollection',
            features: [
              { type: 'Feature', id: 1, properties: { w: 2 }, geometry: { type: 'Point', coordinates: [0, 0] } },
              { type: 'Feature', id: 2, properties: { w: 3 }, geometry: { type: 'Point', coordinates: [0.01, 0] } },
              { type: 'Feature', id: 3, properties: { w: 5 }, geometry: { type: 'Point', coordinates: [1, 0] } },
            ],
          },
        },
      },
      layers: [{ id: 'c', type: 'circle', source: 'clusters', layout: { visibility: 'none' } }],
    };
    const overlay = {
      scope: 'search',
      style: {
        sources: {
          pts: {
            type: 'geojson' as const,
            data: {
              type: 'FeatureCollection' as const,
              features: [
                { type: 'Feature' as const, id: 10, properties: { ok: false }, geometry: { type: 'Point' as const, coordinates: [0, 0] } },
                { type: 'Feature' as const, id: 11, properties: { ok: true }, geometry: { type: 'Point' as const, coordinates: [2, 0] } },
              ],
            },
          },
        },
        layers: [{ id: 'dots', type: 'circle' as const, source: 'pts', filter: ['==', ['get', 'ok'], true] as const }],
      },
    };
    const wide = { center: [0, 0] as [number, number], zoom: 0, width: 128, height: 128 };
    await worker.submit({ style, overlays: [overlay], view: wide });
    const f1 = (await worker.render())!;
    assert.equal(worker.presentFrame(f1, () => {}), true);
    const map1 = worker.presented.getSnapshot()!;

    const srcBase = await map1.querySourceFeatures('clusters');
    assert.equal(srcBase.features.length, 1);
    assert.equal(srcBase.features[0].properties.point_count, 3);
    assert.equal(srcBase.features[0].properties.sum, 10);
    const clusterId = Number(srcBase.features[0].properties.cluster_id);

    const expZoom = await map1.getClusterExpansionZoom('clusters', clusterId);
    assert.ok(Number.isInteger(expZoom) && expZoom > 0 && expZoom <= 15);
    const children = await map1.getClusterChildren('clusters', clusterId);
    assert.equal(children.length, 2);
    const allLeaves = await map1.getClusterLeaves('clusters', clusterId, { limit: Infinity });
    assert.equal(allLeaves.length, 3);
    const page = await map1.getClusterLeaves('clusters', clusterId, { limit: 2, offset: 1 });
    assert.deepEqual(page.map(f => f.id), allLeaves.slice(1, 3).map(f => f.id));

    const ovHits = await map1.querySourceFeatures({ scope: 'search', id: 'pts' }, { filter: ['==', ['get', 'ok'], false] });
    assert.deepEqual(ovHits.features.map(f => [f.scope, f.source, f.id]), [['search', 'pts', 10]]);

    // Presenting a newer frame retires the old WorkerPresentedMap across all source/cluster RPCs.
    await worker.submit({ style: { version: 8, sources: {}, layers: [] }, view: wide });
    const f2 = (await worker.render())!;
    assert.equal(worker.presentFrame(f2, () => {}), true);
    await assert.rejects(() => map1.querySourceFeatures('clusters'), /no longer active/);
    await assert.rejects(() => map1.getClusterExpansionZoom('clusters', clusterId), /no longer active/);
    await assert.rejects(() => map1.getClusterChildren('clusters', clusterId), /no longer active/);
    await assert.rejects(() => map1.getClusterLeaves('clusters', clusterId), /no longer active/);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

{
  // Worker retryFailed() recovers a manual-retry progressive session without a camera gesture.
  const seed = createMapSession({ wasm });
  await seed.submit({
    view: { center: [0, 0], zoom: 0, width: 64, height: 64 },
    style: { version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#00ff00' } }] },
  });
  const tilePng = await (await seed.render())!.image.toPng();
  seed.dispose();

  const { port1, port2 } = new MessageChannel();
  let attempts = 0;
  const errors: unknown[] = [];
  const stop = serveWorkerSession(port2, ({ loadResource, onError }) =>
    createMapSession({ wasm, progressive: true, retryPolicy: 'manual', loadResource, onError }),
  );
  const worker = createWorkerSession(port1, {
    onError: e => errors.push(e),
    loadResource: async () => {
      attempts++;
      if (attempts === 1) throw new Error('worker-503');
      return tilePng;
    },
  });
  const invalidations: (number | undefined)[] = [];
  worker.subscribe(revision => { invalidations.push(revision); });
  try {
    const raster: StyleSpecification = {
      version: 8,
      sources: { r: { type: 'raster', tiles: ['w/{z}/{x}/{y}'], tileSize: 512 } },
      layers: [{ id: 'r', type: 'raster', source: 'r', paint: { 'raster-fade-duration': 0 } }],
    };
    await worker.submit({ style: raster, view: { center: [0, 0], zoom: 0, width: 64, height: 64 } });
    const f0 = (await worker.render())!;
    assert.equal(f0.isLoading, true);
    assert.equal(invalidations[0], f0.revision);
    for (let i = 0; i < 6; i++) await new Promise(r => setImmediate(r));
    assert.equal(attempts, 1);
    assert.equal(errors.length, 1);

    // Manual policy does not retry on render alone.
    await worker.render();
    assert.equal(attempts, 1);

    // retryFailed() clears failure state once, coalesces the second call, and notifies.
    const before = invalidations.length;
    assert.equal(await worker.retryFailed(), true);
    assert.equal(await worker.retryFailed(), false);
    assert.ok(invalidations.length >= before + 1);
    await worker.render();
    for (let i = 0; i < 6; i++) await new Promise(r => setImmediate(r));
    assert.equal(attempts, 2);
    const fDone = (await worker.render())!;
    assert.equal(fDone.isLoading, false);
    assert.ok(invalidations.slice(1).every(revision => revision === undefined));
    assert.equal(await worker.retryFailed(), false);
    worker.dispose();
    assert.equal(await worker.retryFailed(), false);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// 6. Immutable worker sessions omit unchanged top-level snapshot branches from postMessage
//    and reuse worker-side references across pans, bursts, rejections, and updates.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({ wasm, immutable: true, cache: { ttlMs: Infinity } }));
  const worker = createWorkerSession(port1, { immutable: true });
  let styleReads = 0;
  let overlayReads = 0;
  function countedStyle(x: number, color = '#70eece') {
    const s: StyleSpecification = { ...dotStyle(x, color), transition: { duration: 0 } };
    const layers = s.layers;
    Object.defineProperty(s, 'layers', { enumerable: true, get() { styleReads++; return layers; } });
    return s;
  }
  function countedOverlay(scope: string, x: number) {
    const s = dotStyle(x, '#2244ff');
    const layers = s.layers.slice(1);
    Object.defineProperty(s, 'layers', { enumerable: true, get() { overlayReads++; return layers; } });
    return { scope, style: s };
  }
  try {
    const s1 = countedStyle(0);
    const overlays1 = [countedOverlay('pins', 20)];
    const globalState = { mode: 'day' };
    assert.equal((await worker.submit({ style: s1, overlays: overlays1, globalState, view })).status, 'applied');
    assert.equal(styleReads, 1);
    assert.equal(overlayReads, 1);

    // Repeated pans and overlapping pan bursts reuse style & overlays without cloning them across the port.
    assert.equal((await worker.submit({ style: s1, overlays: overlays1, globalState, view: { ...view, center: [degree, 0] } })).status, 'applied');
    await Promise.all([2, 3, 4].map(dx =>
      worker.submit({ style: s1, overlays: overlays1, globalState, view: { ...view, center: [dx * degree, 0] } }),
    ));
    assert.equal(styleReads, 1, 'immutable style must not be re-cloned on pans');
    assert.equal(overlayReads, 1, 'immutable overlays must not be re-cloned on pans');

    // A rejected submission leaves the confirmed references intact.
    assert.equal((await worker.submit({ style: s1, overlays: overlays1, globalState, view: { ...view, width: -1 } })).status, 'rejected');
    assert.equal((await worker.submit({ style: s1, overlays: overlays1, globalState, view })).status, 'applied');
    assert.equal(styleReads, 1);
    assert.equal(overlayReads, 1);

    // Replacing style transmits the new style while still reusing unchanged overlays.
    const s2 = countedStyle(-10, '#ff3366');
    assert.equal((await worker.submit({ style: s2, overlays: overlays1, globalState, view })).status, 'applied');
    assert.equal(styleReads, 2);
    assert.equal(overlayReads, 1, 'changing style keeps unchanged overlays elided');

    const frame = (await worker.render(1000))!;
    const px = (x: number) => [...frame.image.data.subarray((32 * 128 + x) * 4, (32 * 128 + x) * 4 + 4)];
    assert.deepEqual(px(64 + 20), [0x22, 0x44, 0xff, 0xff]);
    assert.deepEqual(px(64 - 10), [0xff, 0x33, 0x66, 0xff]);
    assert.equal((await worker.submit({ style: s2, globalState, view })).status, 'applied');
    assert.equal(styleReads, 2, 'removing overlays keeps unchanged style elided');
    const baseOnly = (await worker.render(2000))!;
    assert.deepEqual([...baseOnly.image.data.subarray((32 * 128 + 64 + 20) * 4, (32 * 128 + 64 + 20) * 4 + 4)], [0xea, 0x74, 0x37, 0xff]);
    assert.deepEqual([...baseOnly.image.data.subarray((32 * 128 + 54) * 4, (32 * 128 + 54) * 4 + 4)], [0xff, 0x33, 0x66, 0xff]);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// Rebuilding overlay wrappers must not clone an unchanged immutable selection.
// Both scopes use the same local source and feature IDs, with opposite colors.
for (const immutable of [false, true]) {
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, createMapSession({
    wasm, immutable, overlayErrorPolicy: 'retain-last-valid', cache: { ttlMs: Infinity },
  }));
  const worker = createWorkerSession(port1, { immutable });
  const style: StyleSpecification = { version: 8, sources: {}, layers: [] };
  let reads = 0;
  let selected = true;
  const left = [{ source: 'point', id: 1, get state() { reads++; return { selected }; } }];
  const right = [{ source: 'point', id: 1, state: { selected: false } }];
  const overlay = (scope: string, x: number, featureState?: MapOverlay['featureState']): MapOverlay => ({
    scope, featureState,
    style: {
      sources: dotStyle(x).sources,
      layers: [{ id: 'dot', type: 'circle', source: 'point', paint: {
        'circle-radius': 6, 'circle-color': ['case', ['boolean', ['feature-state', 'selected'], false], 'red', 'blue'],
      } }],
    },
    ...(scope === 'left' && { sourceVersions: { point: 1 } }),
  });
  const pair = () => [overlay('left', -16, left), overlay('right', 16, right)];
  const blue = [0, 0, 255, 255], red = [255, 0, 0, 255];
  async function colors(expected: number[]) {
    const frame = (await worker.render())!;
    const pixel = (x: number) => [...frame.image.data.slice((32 * 128 + x) * 4, (32 * 128 + x + 1) * 4)];
    assert.deepEqual(pixel(48), expected);
    assert.deepEqual(pixel(80), blue);
  }
  try {
    const first = pair();
    assert.equal((await worker.submit({ style, view, overlays: first })).status, 'applied');
    await colors(red);
    await worker.submit({ style, view, overlays: first });
    if (!immutable) selected = false;
    await worker.submit({ style, view, overlays: pair().reverse() });
    await colors(immutable ? red : blue);
    assert.equal(reads, immutable ? 1 : 3);
    if (immutable) {
      const before = reads;
      await Promise.all([1, 2, 0].map(dx =>
        worker.submit({ style, overlays: pair(), view: { ...view, center: [dx * degree, 0] } })));
      assert.equal(reads, before, 'pan bursts keep the same confirmed state');
      await colors(red);

      const changed = [overlay('left', -16, right), pair()[1]];
      assert.equal((await worker.submit({ style, overlays: changed, view: { ...view, width: -1 } })).status, 'rejected');
      await worker.submit({ style, view, overlays: changed });
      await colors(blue);
      await worker.submit({ style, view, overlays: pair() });
      await colors(red);
      const removed = worker.submit({ style, view, overlays: [pair()[1]] });
      const restored = worker.submit({ style, view, overlays: pair() });
      await Promise.all([removed, restored]);
      await colors(red);
      const broken = overlay('left', -16, right);
      broken.style.layers = [{ id: 'dot', type: 'circle', source: 'point', paint: { 'circle-radius': -1 } }];
      const retained = await worker.submit({ style, view, overlays: [broken, pair()[1]] });
      assert.equal(retained.status, 'unchanged');
      assert.equal(retained.diagnostics[0]?.recovery, 'retained');
      await colors(red);
      // Repair the style, keeping the selection from the broken declaration.
      await worker.submit({ style, view, overlays: changed });
      await colors(blue);
      await worker.submit({ style, view, overlays: pair() });
      await worker.submit({ style, view, overlays: [overlay('left', -16), pair()[1]] });
      await colors(blue);
    }
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

{
  // Views sent during a draw share one update but never replace a declaration waiting before them.
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, () => createMapSession({ wasm }));
  const worker = createWorkerSession(port1);
  const at = (x: number): View => ({ ...view, center: [x * degree, 0] });
  try {
    await worker.submit({ style: dotStyle(0), view });
    const drawing = worker.render(0);
    const outcomes = [
      worker.submit({ style: dotStyle(0, '#0000ff'), view }), worker.submitView(at(1)), worker.submitView(at(2)),
    ];
    assert.equal(worker.present((await drawing)!, () => {}), true);
    // The declaration may be published before the view arrives.
    assert.deepEqual((await Promise.all(outcomes)).slice(1).map(o => o.status), ['superseded', 'applied']);
    // Finish the color transition.
    await worker.render(1);
    const frame = (await worker.render(1000))!;
    assert.deepEqual(frame.view.center, at(2).center);
    assert.deepEqual([...frame.image.data.slice((32 * 128 + 62) * 4, (32 * 128 + 62) * 4 + 4)], [0, 0, 255, 255]);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// A picture from a GPU reaches the page without being read back, which would wait for the GPU and copy every pixel.
{
  const { port1, port2 } = new MessageChannel();
  const session = createMapSession({ wasm });
  // Node has no ImageBitmap. A port can also be transferred and closed.
  const bitmap = new MessageChannel().port1 as unknown as ImageBitmap;
  const stop = serveWorkerSession(port2, { ...session, async render(nowMs, hints) {
    const { revision, sequence, view, width, height, attributions, isLoading, needsRedraw } = (await session.render(nowMs, hints))!;
    return { revision, sequence, view, width, height, attributions, isLoading, needsRedraw, renderer: 'webgpu', bitmap,
      get image(): never { throw new Error('the picture was read back'); }, readImage: () => Promise.reject(new Error('the picture was read back')) };
  } });
  const worker = createWorkerSession(port1);
  try {
    await worker.submit({ style: dotStyle(0), view });
    const frame = (await worker.render())!;
    assert.equal(frame.renderer, 'webgpu');
    assert.ok(frame.bitmap);
    assert.equal(frame.needsRedraw, false);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

// The worker prepares the hits of a frame that stays, once, but not those of frames that are replaced soon.
{
  const { port1, port2 } = new MessageChannel();
  const session = createMapSession({ wasm, queryable: true });
  const asked: number[] = [];
  const stop = serveWorkerSession(port2, { ...session, presented: { ...session.presented, getSnapshot() {
    const shown = session.presented.getSnapshot();
    return shown && { ...shown, queryRenderedFeatures(...args) {
      asked.push(shown.sequence);
      return shown.queryRenderedFeatures(...args);
    } };
  } } });
  const worker = createWorkerSession(port1);
  try {
    let last = 0;
    for (const x of [0, 5, 10]) {
      await worker.submit({ style: dotStyle(x), view });
      const frame = (await worker.render())!;
      assert.ok(worker.presentFrame(frame, () => {}));
      last = frame.sequence;
    }
    await new Promise(resolve => setTimeout(resolve, 500));
    assert.deepEqual(asked, [last]);
    const { features } = await worker.presented.getSnapshot()!.queryRenderedFeatures([64 + 10, 32]);
    assert.deepEqual(features.map(f => f.layer.id), ['marker']);
  } finally {
    worker.dispose();
    stop();
    port1.close();
    port2.close();
  }
}

console.log('ok: worker-session');
