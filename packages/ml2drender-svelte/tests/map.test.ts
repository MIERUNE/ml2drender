// Runs the Svelte 5 components in Chrome against the real Wasm renderer. Set CHROME to use another executable.
import assert from 'node:assert/strict';
import { after, before, beforeEach, test } from 'node:test';
import { chromium, type Browser, type Page } from 'playwright-core';
import { createServer, type ViteDevServer } from 'vite';
import type { HarnessState } from './types.ts';

let server: ViteDevServer, browser: Browser, page: Page, errors: string[];

before(async () => {
  server = await createServer({ root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 } });
  await server.listen();
  const { CHROME } = process.env;
  browser = await chromium.launch(CHROME ? { executablePath: CHROME } : { channel: 'chrome' });
});
after(async () => {
  await browser?.close();
  await server?.close();
});
beforeEach(async () => {
  await page?.close();
  page = await browser.newPage();
  errors = [];
  page.on('pageerror', error => errors.push(String(error)));
  page.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await page.goto(new URL(`tests/harness.html?execution=${process.env.EXECUTION ?? 'worker'}`, server.resolvedUrls!.local[0]).href);
  await color('#ffff00');
});

const set = (state: Partial<HarnessState>) => page.evaluate(next => window.harness.set(next), state);
const stats = () => page.evaluate(() => window.harness.stats);
async function color(expected: string, dx = 0, dy = 0, withAlpha = false) {
  await page.waitForFunction(
    ([value, x, y, alpha]) => window.harness?.pixel(x, y, alpha) === value,
    [expected, dx, dy, withAlpha] as const,
    { timeout: 5000 },
  ).catch(async () =>
    assert.equal(await page.evaluate(([x, y, alpha]) => window.harness.pixel(x, y, alpha), [dx, dy, withAlpha] as const), expected),
  );
}
const settle = () => page.evaluate(async () => {
  for (let i = 0; i < 10; i++) await new Promise(resolve => requestAnimationFrame(resolve));
});
const AREA = [60, 60] as const;

test('mount creates one session and unmounting disposes it cleanly', async () => {
  const mounted = await stats();
  assert.deepEqual([mounted.created, mounted.disposed], [1, 0]);
  await set({ mounted: false });
  await settle();
  const afterUnmount = await stats();
  assert.deepEqual([afterUnmount.created, afterUnmount.disposed], [1, 1]);
  await set({ mounted: true });
  await color('#ffff00');
  const again = await stats();
  assert.equal(again.created - again.disposed, 1);
  assert.deepEqual(errors, []);
});

test('equivalent inline map and overlay declarations do not resubmit', async () => {
  await set({ overlays: [{ id: 'red' }] });
  await color('#ff0000', ...AREA);
  await settle();
  const start = await stats();
  await set({ overlays: [{ id: 'red' }] });
  await settle();
  assert.equal((await stats()).submitted.length, start.submitted.length);
  assert.equal((await stats()).outcomes.length, start.outcomes.length);
  await set({ overlays: [{ id: 'red', color: 'blue' }] });
  await color('#0000ff', ...AREA);
});

test('one Svelte flush makes one submission', async () => {
  const start = (await stats()).submitted.length;
  await set({ base: 'black', overlays: [{ id: 'red' }, { id: 'blue' }, { id: 'green' }] });
  await color('#00ff00', ...AREA);
  await settle();
  assert.deepEqual((await stats()).submitted.slice(start), [['red', 'blue', 'green']]);
  await color('#000000', 190, 140);
});

test('order decides stacking across mounts and updates', async () => {
  await set({ overlays: [{ id: 'red', order: 1 }, { id: 'blue', order: 2 }] });
  await color('#0000ff', ...AREA);
  await set({ overlays: [{ id: 'red', order: 3 }, { id: 'blue', order: 2 }] });
  await color('#ff0000', ...AREA);
  await set({ overlays: [{ id: 'blue', order: 2 }] });
  await color('#0000ff', ...AREA);
  await set({ overlays: [{ id: 'red', order: 1 }, { id: 'blue', order: 2 }] });
  await settle();
  await color('#0000ff', ...AREA);
  assert.deepEqual((await stats()).submitted.at(-1), ['red', 'blue']);
});

test('an overlay keeps its slot across base style swaps', async () => {
  await set({ overlays: [{ id: 'red', slot: 'belowLabel' }] });
  await color('#ff0000', ...AREA);
  await color('#ffff00');
  await set({ base: 'black', overlays: [{ id: 'red', color: 'green', slot: 'belowLabel' }] });
  await color('#00ff00', ...AREA);
  await color('#ffff00');
  await color('#000000', 190, 140);
});

test('nested Svelte $state mutations update the canvas without cloning', async () => {
  await page.evaluate(() => window.harness.useMutableStyle('#0000ff'));
  await color('#0000ff');
  await page.evaluate(() => window.harness.mutateStyleColor('#00ff00'));
  await color('#00ff00');

  // Mutate nested `view.center[0]` in place and check it shifts the dot off center, revealing green below.
  await set({ dot: true });
  await color('#ff00ff');
  await page.evaluate(() => window.harness.mutateCenterLng(30));
  await color('#00ff00');
  assert.deepEqual(errors, []);
});

test('editing a FeatureSet inside a deep $state style never reads the whole collection', async () => {
  await page.evaluate(() => window.harness.useFeatureSet(2000));
  await color('#ff00ff');
  const reads = await page.evaluate(() => window.harness.featureReads());
  await page.evaluate(() => window.harness.moveSite(5));
  await color('#ffffff');
  await page.evaluate(() => window.harness.undoSite());
  await color('#ff00ff');
  // Another reactive part of the same style.
  await page.evaluate(() => window.harness.mutateStyleColor('#00ff00'));
  await color('#00ff00', 190, 140);
  assert.equal(await page.evaluate(() => window.harness.featureReads()) - reads, 0);
  assert.deepEqual(errors, []);
});

test('dynamic globe mode renders sphere, hides far-side markers, and keeps gestures working', async () => {
  await set({ globe: true, dot: true, markerLng: 0 });
  await page.evaluate(() => window.harness.setView({ center: [0, 0], zoom: 0 }));
  // Center is on the sphere (yellow/magenta), top-left corner is outside the globe disk (transparent).
  await color('#00000000', -195, -145, true);
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), true);

  // Moving marker to the far side of the Earth hides it automatically.
  await set({ markerLng: 180 });
  await settle();
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), false);

  // Wheel zoom works in globe mode without remounting the session.
  const beforeCreated = (await stats()).created;
  await page.evaluate(() => window.harness.wheel(-150));
  await settle();
  assert.ok((await page.evaluate(() => window.harness.camera().zoom)) > 0);
  assert.equal((await stats()).created, beforeCreated);
  assert.deepEqual(errors, []);
});

test('overlay error isolation keeps valid siblings and camera active', async () => {
  await set({ mounted: false });
  await settle();
  await set({ mounted: true, retain: true, overlays: [{ id: 'good', color: 'green', order: 1 }] });
  await color('#00ff00', ...AREA);
  await set({ overlays: [{ id: 'good', color: 'blue', order: 1 }, { id: 'bad', color: 'broken', order: 2 }] });
  await color('#0000ff', ...AREA);
  await page.evaluate(() => window.harness.wheel(-100));
  assert.ok((await page.evaluate(() => window.harness.camera().zoom)) > 4);
  assert.deepEqual(errors, []);
});

test('gestures accumulate and leave unrelated bystander effects alone', async () => {
  const zoom = () => page.evaluate(() => window.harness.camera().zoom);
  const before = await stats();
  await page.evaluate(() => window.harness.wheel(-100));
  const one = await zoom() - 4;
  assert.ok(one > 0);
  await page.evaluate(() => window.harness.wheel(-100, -100, -100, -100));
  assert.ok(Math.abs(await zoom() - 4 - one * 5) < 1e-9);
  await settle();
  assert.equal((await stats()).bystander, before.bystander);
});

test('moving the camera does not submit the declaration again', async () => {
  await set({ overlays: [{ id: 'green' }] });
  await color('#00ff00', ...AREA);
  await settle();
  const before = await stats();
  const camera = () => page.evaluate(() => window.harness.camera().zoom);
  const zoom = await camera();
  await page.evaluate(() => window.harness.wheel(-100, -100));
  await settle();
  assert.ok(await camera() > zoom);
  const after = await stats();
  assert.equal(after.submitted.length, before.submitted.length);
  assert.ok(after.outcomes.length > before.outcomes.length);
  // A later declaration still arrives in full.
  await set({ overlays: [{ id: 'green' }, { id: 'red' }] });
  await color('#ff0000', ...AREA);
});

test('HTML marker stays aligned with canvas dot during continuous zooming', async () => {
  await set({ dot: true, markerLng: 0 });
  await color('#ff00ff');
  const { drift, moved } = await page.evaluate(() => window.harness.markerDrift(20));
  assert.ok(moved >= 5, `expected marker to move across frames, moved=${moved}`);
  assert.ok(drift < 1.0, `expected < 1 px marker drift, got ${drift}`);
  assert.deepEqual(errors, []);
});

test('without onViewChange the page keeps its scrolling', async () => {
  const canvas = () => page.evaluate(() => {
    const takesWheel = window.harness.takesWheel();
    const el = document.querySelector('canvas')!;
    return { takesWheel, touchAction: getComputedStyle(el).touchAction, tabIndex: el.tabIndex };
  });
  assert.deepEqual(await canvas(), { takesWheel: true, touchAction: 'none', tabIndex: 0 });
  await set({ mounted: false });
  await set({ mounted: true, still: true });
  await color('#ffff00');
  assert.deepEqual(await canvas(), { takesWheel: false, touchAction: 'auto', tabIndex: -1 });
});

test('sessionOptions requests WebGPU and still draws a globe on the CPU', async () => {
  await set({ mounted: false });
  const execution = process.env.EXECUTION === 'main' ? 'main' : 'worker';
  const module = page.waitForRequest(request => new URL(request.url()).pathname.endsWith('/ml2drender_webgpu.wasm'), { timeout: 5000 });
  await Promise.all([
    module,
    set({ mounted: true, plain: true, webgpu: execution, globe: true, overlays: [{ id: 'red', order: 1 }] }),
  ]);
  await color('#ff0000', ...AREA);
  assert.deepEqual(errors, []);
});

test('by default an invalid overlay is logged once and leaves the others alone', async () => {
  await set({ mounted: false });
  await set({ mounted: true, plain: true, overlays: [{ id: 'red', order: 1 }] });
  await color('#ff0000', ...AREA);
  await set({ base: 'black', overlays: [{ id: 'red', color: 'broken', order: 1 }, { id: 'blue', order: 0 }] });
  await color('#000000', 190, 140);
  await color('#ff0000', ...AREA);
  await page.evaluate(() => window.harness.wheel(-10, -10));
  await settle();
  assert.equal(errors.length, 1, errors.join());
  assert.match(errors[0], /invalid parts/);
});

test('changing onViewChange after mount keeps canvas attributes aligned with mount-time gestures', async () => {
  const canvas = () => page.evaluate(() => {
    const el = document.querySelector('canvas')!;
    return { takesWheel: window.harness.takesWheel(), touchAction: getComputedStyle(el).touchAction, tabIndex: el.tabIndex };
  });
  await set({ still: true });
  await settle();
  assert.deepEqual(await canvas(), { takesWheel: true, touchAction: 'none', tabIndex: 0 });
  await set({ mounted: false });
  await set({ mounted: true, still: true });
  await color('#ffff00');
  await set({ still: false });
  await settle();
  assert.deepEqual(await canvas(), { takesWheel: false, touchAction: 'auto', tabIndex: -1 });
  assert.deepEqual(errors, []);
});

test('crs prop forwards projected views, avoids redundant resubmits, and switches back to Mercator', async () => {
  await set({ dot: true, markerLng: 180 });
  await color('#ff00ff');
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), true);

  await set({ crs: 'ortho', markerLng: 180 });
  await settle();
  await color('#ff00ff');
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), false);

  const before = await stats();
  await set({ crs: 'ortho' });
  await settle();
  const after = await stats();
  assert.equal(after.submitted.length, before.submitted.length);

  const zoomBefore = await page.evaluate(() => window.harness.camera().zoom);
  await page.evaluate(() => window.harness.wheel(-150));
  await settle();
  assert.ok((await page.evaluate(() => window.harness.camera().zoom)) > zoomBefore);

  await set({ crs: 'none', markerLng: 180 });
  await settle();
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), true);
  assert.deepEqual(errors, []);
});
