// Resources that arrive but cannot be read. Shared by the Wasm and Node packages.
import assert from 'node:assert/strict';
import type { InitOptions, MapRenderer, MapSession, ResourceFailure, StyleSpecification, View } from '../src/index.ts';

const view: View = { center: [0, 0], zoom: 1, width: 64, height: 64 };
const html = new TextEncoder().encode('<!doctype html><title>Sign in</title>');
const style: StyleSpecification = {
  version: 8,
  sources: {
    r: { type: 'raster', tiles: ['r/{z}/{x}/{y}'], tileSize: 512 },
    g: { type: 'geojson', data: 'g.json' },
  },
  layers: [
    { id: 'b', type: 'background', paint: { 'background-color': '#00f' } },
    { id: 'r', type: 'raster', source: 'r' },
    { id: 'g', type: 'fill', source: 'g' },
  ],
};

const urls = ['g.json', 'r/0/0/0', 'r/1/0/0', 'r/1/0/1', 'r/1/1/0', 'r/1/1/1'];

export async function checkResourceErrors(
  init: (style: StyleSpecification, options: InitOptions) => Promise<Pick<MapRenderer, 'renderView' | 'dispose'>>,
  createSession: (options: InitOptions) => MapSession,
) {
  const missing = await (await init(style, { loadResource: async () => null })).renderView(view);
  const draw = async (options: InitOptions) =>
    (await init(style, { loadResource: async () => html, ...options })).renderView(view);

  for (const ttlMs of [0, 1000]) {
    const failures: ResourceFailure[] = [];
    const image = await draw({ cache: { ttlMs }, onResourceError: failure => failures.push(failure) });
    assert.deepEqual(image.data, missing.data, 'the map is still drawn');
    // An unreadable raster tile is replaced by its parent, which is unreadable too.
    assert.deepEqual(failures.map(f => f.url).sort(), urls);
    assert.deepEqual(failures.find(f => f.kind === 'geojson'), {
      url: 'g.json', kind: 'geojson', message: 'Could not read GeoJSON g.json: the response is an HTML or XML document',
    });
  }
  const none: ResourceFailure[] = [];
  await draw({ loadResource: async () => null, onResourceError: failure => none.push(failure) });
  assert.deepEqual(none, [], '404 is not a failure');
  await assert.rejects(draw({ onResourceError: ({ message }) => { throw new Error(message); } }), /Could not read/);

  // Renderers stay quiet by default. Sessions warn.
  const { warn } = console;
  const warnings: unknown[] = [];
  console.warn = (...args) => warnings.push(...args);
  try {
    await draw({});
    assert.deepEqual(warnings, []);
    const session = createSession({ loadResource: async () => html });
    await session.submit({ style, view });
    for (let i = 0; i < 50 && warnings.length < urls.length; i++) {
      await session.render();
      await new Promise(resolve => setTimeout(resolve, 5));
    }
    session.dispose();
    assert.equal(warnings.length, urls.length);
    assert.ok(warnings.every(w => String(w).startsWith('Could not read')));
  } finally {
    console.warn = warn;
  }
  console.log('ok: unreadable resources');

  // One view needs a single tile, another needs that tile and three more.
  const signals = new Map<string, AbortSignal>();
  let started!: () => void;
  const shared = new Promise<void>(resolve => { started = resolve; });
  const failure = new Error('tile unavailable');
  let retry = false;
  const renderer = await init({
    version: 8,
    sources: { v: { type: 'vector', tiles: ['v/{z}/{x}/{y}'] } },
    layers: [{ id: 'v', type: 'fill', source: 'v', 'source-layer': 'land' }],
  }, {
    loadResource: async (url, signal) => {
      if (retry) return null;
      assert.ok(signal);
      assert.ok(!signals.has(url), 'the two views share one download');
      signals.set(url, signal);
      if (url === 'v/1/1/1') throw failure;
      started();
      return new Promise<never>((_, reject) => {
        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
      });
    },
  });
  const controller = new AbortController();
  const sibling = renderer.renderView({ ...view, center: [-90, 60] }, { signal: controller.signal });
  await shared;
  await assert.rejects(renderer.renderView(view), error => error === failure);
  assert.equal(signals.get('v/1/1/1')?.aborted, false, 'the request that already failed is settled');
  assert.equal(signals.get('v/1/0/0')?.aborted, false, 'the sibling still needs its tile');
  assert.equal(signals.get('v/1/0/1')?.aborted, true, 'the failed draw released its other tiles');
  assert.equal(signals.get('v/1/1/0')?.aborted, true);
  controller.abort();
  await assert.rejects(sibling, { name: 'AbortError' });
  assert.equal(signals.get('v/1/0/0')?.aborted, true, 'the failed draw no longer counts as a waiter');
  retry = true;
  await renderer.renderView(view);
  renderer.dispose();
  console.log('ok: a failed draw releases only its own downloads');
}
