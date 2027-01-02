// createBrowserMap with WebGPU in Chrome, compared with the same map on the CPU. Needs both Wasm modules in
// packages/ml2drender/wasm (pnpm build:wasm && pnpm build:wasm:webgpu). Set CHROME to use another executable,
// and SOFTWARE_GPU=1 on a machine without a GPU.
import assert from 'node:assert/strict';
import { after, before, describe, test } from 'node:test';
import { chromium, type Browser, type Page } from 'playwright-core';
import { createServer, type ViteDevServer } from 'vite';
import type { Tests } from './browser-map-page.ts';

let server: ViteDevServer, browser: Browser, url: string;
before(async () => {
  server = await createServer({ root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 } });
  await server.listen();
  url = new URL('tests/browser-map.html', server.resolvedUrls!.local[0]).href;
  const { CHROME, SOFTWARE_GPU } = process.env;
  browser = await chromium.launch({
    ...(CHROME ? { executablePath: CHROME } : { channel: 'chrome' }), args: [
      '--enable-unsafe-webgpu', ...(SOFTWARE_GPU ? ['--use-webgpu-adapter=swiftshader', '--enable-unsafe-swiftshader'] : []),
    ],
  });
});
after(async () => {
  await browser?.close();
  await server?.close();
});

async function open(before?: (page: Page) => Promise<void>) {
  const page = await browser.newPage({ viewport: { width: 1100, height: 600 } });
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(String(error)));
  page.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await before?.(page);
  await page.goto(url);
  await page.waitForFunction(() => window.maps);
  const run = <K extends keyof Tests>(name: K, ...args: Parameters<Tests[K]>): Promise<Awaited<ReturnType<Tests[K]>>> =>
    page.evaluate(([name, args]) => (window.maps[name as K] as (...a: unknown[]) => Promise<never>)(...args as unknown[]), [name, args] as const);
  return { page, errors, run };
}

/** A software adapter rounds translucent areas by up to four steps. */
const SOFT = process.env.SOFTWARE_GPU ? 15_000 : 40;

type State = Awaited<ReturnType<Tests['open']>>;
function same(state: State, renderer: 'cpu' | 'webgpu' = 'webgpu', edge = 40, soft = edge && SOFT) {
  assert.equal(state.renderer, renderer, state.fallback);
  assert.deepEqual(state.errors, []);
  assert.ok(state.size && state.hits, JSON.stringify(state));
  assert.ok(state.colors > 20 && state.hitCount > 24, 'the map shows features');
  // Edges can round differently on a GPU.
  assert.ok(state.far <= edge && state.different <= soft, JSON.stringify(state));
  const [a, b] = JSON.parse(state.where);
  assert.deepEqual(a, b);
}

for (const execution of ['worker', 'main'] as const) describe(`drawn in ${execution}`, () => {
  test('edits, cameras, states and projections match the CPU', async t => {
    const { page, errors, run } = await open();
    const check = async (name: string, state: State, soft?: number) => {
      t.diagnostic(`${name}: ${JSON.stringify(state)}`);
      same(state, 'webgpu', 40, soft);
    };
    await check('open', await run('open', execution));
    await check('move', await run('move', 350, 320));
    await check('pan', await run('camera', 37, 12));
    await check('zoom and turn', await run('camera', 10, 12.6, 30));
    await check('burst', await run('burst'));
    await check('north up', await run('camera', 0, 12));
    await check('state', await run('state'));
    await check('hover', await run('hoverStyle'));
    // The CPU and the GPU round the soft edges of projected lines by a few steps.
    await check('plane CRS', await run('plane'), 15_000);
    await check('Mercator again', await run('back'));
    for (const zoom of [11, 11.3, 11.7, 12]) await check(`globe at zoom ${zoom}`, await run('globe', zoom), 400);
    await check('edit on a globe', await run('globe', 11.3, 350), 400);
    // Cuts of lines next to their corners must not show, whether at the edge of a tile or in it.
    await check('globe beside a tile edge', await run('camera', 100, 11), 400);
    await check('globe with more cells', await run('camera', 60, 10), 400);
    await check('flat again', await run('flat'));
    assert.deepEqual(await run('image'), { renderer: 'webgpu', bytes: 512 * 512 * 4, opaque: 255 });
    assert.deepEqual(errors, []);
    await page.close();
  });
});

const TRANSITION = ['interpolate', ['linear'], ['zoom'], 1, 'vertical-perspective', 5, 'mercator'];
for (const execution of ['worker', 'main'] as const) test(`globes match the CPU and \`project\` in ${execution}`, async t => {
  const { page, errors, run } = await open();
  await run('open', execution);
  const sky = { sky: { 'atmosphere-blend': 1 }, light: { position: [1.5, 60, 70] } };
  for (const [name, ...args] of [
    ['first', 'globe', { center: [10, 20], zoom: 2 }],
    ['edit', 'globe', { center: [10, 20], zoom: 2 }, 3],
    ['turn', 'globe', { center: [10, 20], zoom: 2, bearing: 40 }, 3],
    ['small', 'globe', { center: [10, 20], zoom: 0 }],
    ['antimeridian', 'globe', { center: [179, 0], zoom: 2 }],
    ['pole', 'globe', { center: [0, 80], zoom: 2 }],
    ['atmosphere', 'globe', { center: [10, 20], zoom: 1 }, 0, sky],
    ['vertical perspective', 'vertical-perspective', { center: [-30, 40], zoom: 3 }],
    ['begins to unroll', TRANSITION, { center: [10, 20], zoom: 1.5 }],
    ['half unrolled', TRANSITION, { center: [10, 20], zoom: 3 }],
    ['half unrolled at the antimeridian', TRANSITION, { center: [179, 0], zoom: 3 }],
    ['almost flat', TRANSITION, { center: [10, 20], zoom: 4.9 }],
    ['flat', TRANSITION, { center: [10, 20], zoom: 5 }],
    ['identity', 'identity', { center: [10, 20], zoom: 2 }],
  ] as const) {
    const state = await run('world', ...args as unknown as Parameters<Tests['world']>);
    t.diagnostic(`${name}: ${JSON.stringify(state)}`);
    assert.equal(state.renderer, 'webgpu', state.fallback);
    assert.ok(state.size && state.hits && state.colors > 10, name);
    // Thin lines seen from the side differ in single pixels of their soft edges. Of a map in transition, the
    // background of the CPU goes on beyond the edge.
    assert.ok(state.elsewhere <= (name === 'begins to unroll' ? 3500 : 600), `${name}: ${state.elsewhere} pixels are elsewhere`);
    // The air hides the color of one mark. Another is cut at the horizon, which moves its middle.
    assert.ok(state.seen && state.astray <= (name === 'atmosphere' ? 1 : 0), `${name}: a mark is not where project puts it`);
    assert.ok(state.off < 0.75 && state.back < 1e-6, `${name}: ${state.off} and ${state.back} pixels off`);
  }
  // Terrain is left to the CPU, whose clicks do not follow the ground.
  const terrain = await run('terrain');
  assert.match(terrain.fallback!, /terrain/);
  assert.equal(terrain.different, 0);
  assert.deepEqual(errors, []);
  await page.close();
});

test('a lost device shows the map on the CPU until there is another', async t => {
  const { page, errors, run } = await open();
  same(await run('open', 'main'));
  const { during, after, devices } = await run('lose');
  t.diagnostic(JSON.stringify({ during, after }));
  assert.match(during.fallback!, /lost/);
  same(during, 'cpu', 0);
  same(after);
  assert.equal(devices, 2);
  same(await run('move', 350, 320));
  assert.deepEqual(errors, []);
  await page.close();
});

test('devices lost long after each other are all replaced', async () => {
  const { page, errors, run } = await open();
  same(await run('open', 'main'));
  // More often than a machine that loses them one after the other may.
  for (let i = 0; i < 5; i++) {
    await run('later', 61_000);
    assert.equal(await run('replace'), 1, `loss ${i}`);
    same(await run('move', 340 + i, 320));
  }
  assert.deepEqual(errors, []);
  await page.close();
});

test('a GPU out of memory gets another try, and other errors do not', async () => {
  const { page, run } = await open();
  same(await run('open', 'main'));
  const full = await run('fail', 'memory');
  assert.match(full.fallback!, /reported an error/);
  same(full, 'cpu', 0);
  assert.equal(full.devices, 1, 'there is time before the next device');
  const again = await run('recover');
  same(again);
  assert.equal(again.devices, 2);
  same(await run('move', 350, 320));
  const wrong = await run('fail', 'validation');
  same(wrong, 'cpu', 0);
  await new Promise(resolve => setTimeout(resolve, 6000));
  const moved = await run('move', 340, 310);
  same(moved, 'cpu', 0);
  assert.match(moved.fallback!, /reported an error/);
  await page.close();
});

test('a browser without WebGPU shows the map on the CPU', async () => {
  const { page, run } = await open(async page => { await page.addInitScript(() => { Object.defineProperty(navigator, 'gpu', { value: undefined }); }); });
  const state = await run('open', 'main');
  assert.match(state.fallback!, /unavailable/);
  same(state, 'cpu', 0);
  await page.close();
});

test('a browser that gives empty pictures of a WebGPU canvas shows the map on the CPU', async () => {
  const { page, run } = await open(async page => { await page.addInitScript(() => {
    const transfer = OffscreenCanvas.prototype.transferToImageBitmap;
    OffscreenCanvas.prototype.transferToImageBitmap = function () {
      transfer.call(this).close();
      const empty = new OffscreenCanvas(this.width, this.height);
      empty.getContext('2d');
      return transfer.call(empty);
    };
  }); });
  const state = await run('open', 'main');
  assert.match(state.fallback!, /empty pictures/);
  same(state, 'cpu', 0);
  await page.close();
});

// Chrome on Linux without a GPU is such a browser.
test('the map shows, whichever renderer a browser allows', async t => {
  for (const execution of ['worker', 'main'] as const) {
    const { page, run } = await open();
    const state = await run('open', execution);
    t.diagnostic(JSON.stringify(state));
    same(state, state.renderer);
    await page.close();
  }
});

test('the CPU draws frames that WebGPU cannot, and only those', async t => {
  const { page, run } = await open();
  await run('open', 'main');
  const refused = await run('refuse', true);
  t.diagnostic(JSON.stringify(refused));
  assert.equal(refused.renderer, 'cpu');
  assert.equal(refused.fallback, 'dot: a test');
  assert.equal(refused.different, 0);
  same(await run('refuse', false));
  await page.close();
});

test('a WebGPU map does not fetch renderer.wasm until a CPU fallback is needed', async () => {
  const fetched: string[] = [];
  const { page, errors, run } = await open(async page => {
    page.on('request', req => {
      if (req.url().endsWith('.wasm')) fetched.push(new URL(req.url()).pathname.split('/').pop()!);
    });
  });
  const first = await run('openWebGpuOnly', 'main');
  assert.equal(first.renderer, 'webgpu', first.fallback);
  assert.deepEqual(fetched, ['ml2drender_webgpu.wasm']);

  const terrain = await run('switchToTerrain');
  assert.equal(terrain.renderer, 'cpu');
  assert.match(terrain.fallback!, /terrain/);
  assert.ok(fetched.includes('ml2drender_wasm.wasm'), `expected lazy CPU wasm fetch, saw ${fetched}`);
  assert.deepEqual(errors, []);
  await page.close();
});

test('time from an edit to the next frame', async t => {
  const { page, run } = await open();
  await run('open', 'worker');
  t.diagnostic(`median and p95 in ms: ${JSON.stringify(await run('lag', 60))}`);
  await page.close();
});
