// A session replaces a crashed Wasm instance by itself. Run: node tests/crash-recovery.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  createMapSession, MapRenderer,
  type MapSession, type MapSnapshot, type SessionOptions, type StyleSpecification, type View,
} from '../src/index.ts';
import { createWorkerSession, serveWorkerSession } from '../src/browser-entry.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const instantiate = WebAssembly.instantiate;
let instances = 0;
/** How many of the next calls to each export crash. */
const traps: Record<string, number> = {};
WebAssembly.instantiate = (async (m: WebAssembly.Module, imports?: WebAssembly.Imports) => {
  const { exports } = await instantiate(m, imports);
  instances++;
  const api: Record<string, unknown> = { ...exports };
  let dead = false;
  for (const [name, call] of Object.entries(exports)) {
    if (typeof call !== 'function') continue;
    api[name] = (...args: number[]) => {
      assert.ok(!dead, `${name} was called on a crashed instance`);
      if (traps[name]) {
        traps[name]--;
        dead = true;
        throw new WebAssembly.RuntimeError(`simulated trap in ${name}`);
      }
      return call(...args);
    };
  }
  return { exports: api };
}) as unknown as typeof WebAssembly.instantiate;

const DRAW = 'renderer_render_frame_ms';
const view: View = { center: [0, 0], zoom: 2, width: 64, height: 48, margin: 0 };
const dot = (color: string, x = 0): StyleSpecification => ({
  version: 8, transition: { duration: 0 },
  sources: { point: { type: 'geojson', data: { type: 'Feature', id: 7, properties: {}, geometry: { type: 'Point', coordinates: [x, 0] } } } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': color } },
    { id: 'dot', type: 'circle', source: 'point', paint: {
      'circle-radius': 8, 'circle-color': ['case', ['boolean', ['feature-state', 'on'], false], '#ffffff', '#000000'],
    } },
  ],
});

interface Run { session: MapSession; errors: unknown[] }
async function using(options: SessionOptions, run: (r: Run) => Promise<void>) {
  const errors: unknown[] = [];
  const session = createMapSession({ wasm, queryable: true, onError: e => errors.push(e), ...options });
  for (const name in traps) delete traps[name];
  instances = 0;
  try {
    await run({ session, errors });
  } finally {
    session.dispose();
  }
}

async function expected(snapshot: MapSnapshot): Promise<Uint8ClampedArray> {
  const session = createMapSession({ wasm });
  try {
    await session.submit(snapshot);
    return (await session.render())!.image.data.slice();
  } finally {
    session.dispose();
  }
}

/** Without a diff of thousands of bytes. */
function same(actual: ArrayLike<number>, wanted: ArrayLike<number>) {
  const at = Array.from(wanted).findIndex((v, i) => v !== actual[i]);
  assert.ok(actual.length === wanted.length && at < 0, `pixels differ at byte ${at}: ${actual[at]} instead of ${wanted[at]}`);
}

// One draw hides the crash. Overlays, feature state, images and the revision survive it.
const full: MapSnapshot = {
  view,
  style: {
    ...dot('#204060'), layers: [...dot('#204060').layers,
      { id: 'icon', type: 'symbol', source: 'point', layout: { 'icon-image': 'pin', 'icon-offset': [12, 8] } }],
  },
  images: { pin: { width: 4, height: 4, data: new Uint8ClampedArray(64).fill(255) } },
  featureState: [{ source: 'point', id: 7, state: { on: true } }],
  overlays: [{ scope: 'extra', style: { sources: dot('red', -3).sources, layers: [dot('red').layers[1]] } }],
} as MapSnapshot;
const fullPixels = await expected(full);
assert.notDeepEqual(fullPixels, await expected({ ...full, images: undefined }));
assert.notDeepEqual(fullPixels, await expected({ ...full, overlays: undefined }));
assert.notDeepEqual(fullPixels, await expected({ ...full, featureState: undefined }));
await using({}, async ({ session, errors }) => {
  await session.submit(full);
  const before = (await session.render())!;
  same(before.image.data, fullPixels);
  traps[DRAW] = 1;
  const after = (await session.render())!;
  same(after.image.data, fullPixels);
  assert.equal(after.revision, before.revision);
  assert.equal(instances, 2);
  assert.equal(errors.length, 1);
  assert.match((errors[0] as Error).message, /crashed and was restarted: simulated trap/);
  assert.ok((errors[0] as Error).cause instanceof WebAssembly.RuntimeError);
  assert.ok(session.presentFrame(after, () => {}));
  const hit = session.presented.getSnapshot()!.queryRenderedFeatures([32, 24]);
  assert.deepEqual(hit.features.map(f => f.id), [7]);

  // Edits apply to the new backend as before.
  const edited = { ...full, style: { ...full.style, layers: full.style.layers.slice(0, 2) } };
  assert.equal((await session.submit(edited)).status, 'applied');
  same((await session.render())!.image.data, await expected(edited));
  assert.equal(instances, 3, 'one of them belongs to expected()');
});

// A view that always crashes gets one new instance per revision, not a loop.
await using({}, async ({ session, errors }) => {
  await session.submit({ view, style: dot('#204060') });
  traps[DRAW] = Infinity;
  const failure = await session.render().catch((error: unknown) => error) as Error;
  assert.match(failure.message, /crashed again on this view.*memoryLimit/);
  assert.match((failure.cause as Error).message, /simulated trap/);
  assert.equal(instances, 2);
  assert.equal(await session.render().catch((error: unknown) => error), failure);
  assert.equal(instances, 2);
  assert.equal(errors.length, 1);
  await session.submitView({ ...view, zoom: 3 });
  await assert.rejects(session.render(), /crashed again/);
  assert.equal(instances, 3);
  traps[DRAW] = 0;
  await session.submitView({ ...view, zoom: 1 });
  const frame = (await session.render())!;
  assert.equal(instances, 4);
  same(frame.image.data, await expected({ view: { ...view, zoom: 1 }, style: dot('#204060') }));
  // The healthy revision after it has an attempt of its own.
  await session.submitView(view);
  traps[DRAW] = 1;
  assert.ok(await session.render());
});

// Overlapping draws share the new instance.
await using({ progressive: false }, async ({ session }) => {
  await session.submit({ view, style: dot('#204060') });
  traps.renderer_render = 1;
  const frames = await Promise.all([session.render(), session.render(), session.render()]);
  assert.ok(frames.every(Boolean));
  assert.equal(instances, 2);
});

// A crash while an edit applies rejects it. The next submission and the previous revision both work.
for (const next of ['draw', 'submit'] as const) {
  await using({}, async ({ session }) => {
    await session.submit({ view, style: dot('#204060') });
    await session.render();
    traps.renderer_apply_layer_edits = 1;
    assert.equal((await session.submit({ view, style: dot('#603020') })).status, 'rejected');
    if (next === 'submit') assert.equal((await session.submit({ view, style: dot('#603020') })).status, 'applied');
    const color = next === 'submit' ? '#603020' : '#204060';
    same((await session.render())!.image.data, await expected({ view, style: dot(color) }));
  });
}

// A crash between draws asks for a redraw, or a map at rest would stay as it is.
const tiled: StyleSpecification = {
  version: 8, sources: { tiles: { type: 'vector', tiles: ['https://tiles.invalid/{z}/{x}/{y}'], maxzoom: 0 } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#123456' } },
    { id: 'fill', type: 'fill', source: 'tiles', 'source-layer': 'a' },
  ],
};
// A single tile, as the arrival of another one would also ask for a redraw.
for (const count of [1, Infinity]) {
  await using({ loadResource: async () => new Uint8Array() }, async ({ session, errors }) => {
    await session.submit({ view: { ...view, zoom: 0 }, style: tiled });
    traps.renderer_provide = count;
    let notify = () => {};
    session.subscribe(() => notify());
    const redrawn = async () => {
      const notified = new Promise<void>((resolve, reject) => {
        notify = resolve;
        setTimeout(() => reject(new Error('no redraw was requested')), 2000).unref();
      });
      const frame = await session.render();
      await notified;
      return frame;
    };
    await redrawn();
    const frame = (await redrawn())!;
    assert.deepEqual([...frame.image.data.subarray(0, 4)], [0x12, 0x34, 0x56, 255]);
    if (count === 1) assert.ok(await session.render());
    else await assert.rejects(session.render(), /crashed again/);
    assert.equal(instances, 2);
    // Only the restart is reported, with what crashed.
    assert.deepEqual(errors.map(e => (e as Error).message), ['The renderer crashed and was restarted: simulated trap in renderer_provide']);
  });
}

// A projected camera moves on the new instance's grid.
const crs = {
  projjson: { type: 'GeographicCRS', name: 'WGS 84', datum: { type: 'GeodeticReferenceFrame', name: 'WGS 84',
    ellipsoid: { name: 'WGS 84', semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
  tileMatrixSet: { origin: [-180, 90] as [number, number], extentAtZoom0: 360 },
};
await using({}, async ({ session }) => {
  const style = dot('#204060');
  await session.submit({ view, style, crs });
  traps[DRAW] = 1;
  same((await session.render())!.image.data, await expected({ view, style, crs }));
  const moved = { ...view, center: [3, 2] as [number, number] };
  assert.equal((await session.submitView(moved)).status, 'applied');
  same((await session.render())!.image.data, await expected({ view: moved, style, crs }));
  // Also when the move is the first to find the crash.
  traps[DRAW] = Infinity;
  await session.submitView(view);
  await assert.rejects(session.render());
  traps[DRAW] = 0;
  assert.equal((await session.submitView(moved)).status, 'applied');
  same((await session.render())!.image.data, await expected({ view: moved, style, crs }));
});

// Disposing or submitting during the restart wins over it.
for (const action of ['dispose', 'submit'] as const) {
  await using({}, async ({ session, errors }) => {
    await session.submit({ view, style: dot('#204060') });
    traps[DRAW] = 1;
    const drawing = session.render();
    while (traps[DRAW]) await Promise.resolve();
    const submitted = action === 'submit' ? session.submit({ view, style: dot('#603020') }) : session.dispose();
    assert.equal(await drawing, undefined);
    if (!submitted) return;
    assert.equal((await submitted).status, 'applied');
    same((await session.render())!.image.data, await expected({ view, style: dot('#603020') }));
    assert.equal(errors.length, 0);
  });
}

// Behind a worker, the host sees one error and the next frame.
{
  const { port1, port2 } = new MessageChannel();
  const stop = serveWorkerSession(port2, host => createMapSession({ ...host, wasm }));
  const errors: unknown[] = [];
  const session = createWorkerSession(port1, { wasm, onError: e => errors.push(e) });
  await session.submit({ view, style: dot('#204060') });
  traps[DRAW] = 1;
  same((await session.render())!.image.data, await expected({ view, style: dot('#204060') }));
  assert.equal(errors.length, 1);
  session.dispose();
  stop();
  port1.close();
  port2.close();
}

// A renderer has no declaration to restore. Its owner still has to create a new one.
{
  const map = await MapRenderer.init(dot('#204060'), { wasm });
  traps.renderer_render = 1;
  await assert.rejects(map.renderView(view), /simulated trap/);
  await assert.rejects(map.renderView(view), /create a new one/);
  map.dispose();
}
WebAssembly.instantiate = instantiate;
console.log('crash recovery: ok');
