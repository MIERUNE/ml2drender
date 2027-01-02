// Runs the components in Chrome under StrictMode. Set CHROME to use another executable
// and EXECUTION=main to draw on the page's thread.
import assert from 'node:assert/strict';
import { after, before, beforeEach, test } from 'node:test';
import { chromium, type Browser, type Page } from 'playwright-core';
import { createServer, type ViteDevServer } from 'vite';
import type { HarnessState } from './harness.tsx';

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
/** Wait until the pixel at an offset from the center has this color. */
async function color(expected: string, dx = 0, dy = 0, withAlpha = false) {
  await page.waitForFunction(
    ([value, x, y, alpha]) => window.harness?.pixel(x, y, alpha) === value,
    [expected, dx, dy, withAlpha] as const,
    { timeout: 5000 },
  ).catch(async () =>
    assert.equal(await page.evaluate(([x, y, alpha]) => window.harness.pixel(x, y, alpha), [dx, dy, withAlpha] as const), expected),
  );
}
/** Let pending submissions and draws finish. */
const settle = () => page.evaluate(async () => {
  for (let i = 0; i < 10; i++) await new Promise(resolve => requestAnimationFrame(resolve));
});
// Inside the overlays, outside the 'label' layer of the base.
const AREA = [60, 60] as const;

test('StrictMode leaves one session, and unmounting leaves none', async () => {
  const mounted = await stats();
  assert.deepEqual([mounted.created, mounted.disposed], [2, 1]);
  await set({ mounted: false });
  await settle();
  const { created, disposed } = await stats();
  assert.deepEqual([created, disposed], [2, 2]);
  await set({ mounted: true });
  await color('#ffff00');
  const again = await stats();
  assert.equal(again.created - again.disposed, 1);
  assert.deepEqual(errors, []);
});

test('one commit makes one submission', async () => {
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

test('without order, a later mount draws on top wherever it is in the JSX', async () => {
  await set({ overlays: [{ id: 'blue' }] });
  await color('#0000ff', ...AREA);
  await set({ overlays: [{ id: 'red' }, { id: 'blue' }] });
  await color('#ff0000', ...AREA);
});

test('an overlay keeps its slot and updates in place when the base style changes', async () => {
  await set({ overlays: [{ id: 'red', slot: 'belowLabel' }] });
  await color('#ff0000', ...AREA);
  await color('#ffff00');
  await set({ base: 'black', overlays: [{ id: 'red', color: 'green', slot: 'belowLabel' }] });
  await color('#00ff00', ...AREA);
  await color('#ffff00');
  await color('#000000', 190, 140);
});

test('gestures in one task accumulate and leave siblings alone', async () => {
  const zoom = () => page.evaluate(() => window.harness.camera().zoom);
  const before = await stats();
  await page.evaluate(() => window.harness.wheel(-100));
  const one = await zoom() - 4;
  assert.ok(one > 0);
  await page.evaluate(() => window.harness.wheel(-100, -100, -100, -100));
  assert.ok(Math.abs(await zoom() - 4 - one * 5) < 1e-9, `${await zoom()} after five steps of ${one}`);
  await settle();
  assert.equal((await stats()).bystander, before.bystander);
});

test('a view the application refuses does not build up', async () => {
  await set({ locked: true });
  await page.evaluate(() => window.harness.wheel(-100, -100, -100));
  await set({ locked: false });
  await page.evaluate(() => window.harness.wheel(-100));
  const locked = await page.evaluate(() => window.harness.camera().zoom);
  await page.evaluate(() => window.harness.wheel(-100));
  const free = await page.evaluate(() => window.harness.camera().zoom);
  assert.ok(Math.abs((free - locked) - (locked - 4)) < 1e-9);
});

test('a marker stays on the drawn frame while the map moves', async () => {
  await set({ dot: true });
  await color('#ff00ff');
  const { drift, moved } = await page.evaluate(() => window.harness.markerDrift(40));
  assert.ok(moved > 10, `moved in ${moved} frames`);
  assert.ok(drift < 1, `${drift} px`);
});

test('Suspense hiding the map keeps its session', async () => {
  await set({ overlays: [{ id: 'red' }] });
  await color('#ff0000', ...AREA);
  const { created } = await stats();
  await set({ suspended: true });
  await settle();
  await set({ suspended: false });
  await settle();
  await color('#ff0000', ...AREA);
  assert.equal((await stats()).created, created);
  assert.deepEqual((await stats()).submitted.at(-1), ['red']);
});

test('a hidden Activity releases the session and restores the map', async () => {
  await set({ overlays: [{ id: 'red' }] });
  await color('#ff0000', ...AREA);
  await set({ hidden: true });
  await settle();
  const hidden = await stats();
  assert.equal(hidden.created, hidden.disposed);
  await set({ hidden: false, overlays: [{ id: 'red', color: 'blue' }] });
  await color('#0000ff', ...AREA);
  const shown = await stats();
  assert.equal(shown.created - shown.disposed, 1);
});

test('an invalid overlay keeps the last map and recovers', async () => {
  await set({ overlays: [{ id: 'red' }] });
  await color('#ff0000', ...AREA);
  await set({ base: 'black', overlays: [{ id: 'red', color: 'broken' }] });
  await settle();
  assert.equal((await stats()).outcomes.at(-1)!.status, 'rejected');
  await color('#ffffff', 190, 140);
  await set({ overlays: [{ id: 'red', color: 'green' }] });
  await color('#00ff00', ...AREA);
  await color('#000000', 190, 140);
});

test('with retain-last-valid only the invalid overlay stays behind', async () => {
  await set({ mounted: false });
  await set({ mounted: true, retain: true, overlays: [{ id: 'red' }] });
  await color('#ff0000', ...AREA);
  await set({ base: 'black', overlays: [{ id: 'red', color: 'broken' }] });
  await color('#000000', 190, 140);
  await color('#ff0000', ...AREA);
});

test('a marker shows on the world copy in view', async () => {
  for (const markerLng of [0, 360, -720]) {
    await set({ dot: true, markerLng });
    await color('#ff00ff');
    const x = await page.evaluate(() => {
      const box = document.getElementById('marker')!.getBoundingClientRect();
      return box.x + box.width / 2;
    });
    assert.ok(Math.abs(x - 200) < 1, `${markerLng}: ${x}`);
  }
});

test('a map at rest recovers from a failed download', async () => {
  await page.evaluate(() => { window.harness.stats.offline = true; });
  await set({ remote: true });
  await page.waitForFunction(() => window.harness.stats.requests > 0);
  await settle();
  await page.evaluate(() => { window.harness.stats.offline = false; });
  await page.waitForFunction(([x, y]) => window.harness.pixel(x, y) === '#ff0000', AREA, { timeout: 8000 });
  const { requests } = await stats();
  await page.waitForTimeout(5500);
  assert.equal((await stats()).requests, requests, 'a complete map stops asking');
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

test('dynamic globe mode renders sphere, hides far-side markers, and keeps gestures working', async () => {
  await set({ base: 'globe', dot: true, markerLng: 0 });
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

test('a first declaration that fails is reported again until it is valid', async () => {
  await set({ mounted: false });
  await set({ mounted: true, overlays: [{ id: 'red', color: 'broken' }] });
  await settle();
  const before = await stats();
  assert.equal(before.outcomes.at(-1)!.status, 'rejected');
  await page.evaluate(() => window.harness.wheel(-100));
  await settle();
  assert.ok((await stats()).submitted.length > before.submitted.length);
  await set({ overlays: [{ id: 'red' }] });
  await color('#ff0000', ...AREA);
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
    set({ mounted: true, plain: true, webgpu: execution, base: 'globe', overlays: [{ id: 'red', order: 1 }] }),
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

test('unrelated parent re-renders skip redundant submit and submitView even with inline overlay records', async () => {
  await set({ overlays: [{ id: 'green' }] });
  await color('#00ff00', ...AREA);
  await settle();
  const before = await stats();
  await set({ tick: 1 });
  await set({ tick: 2 });
  await settle();
  const after = await stats();
  assert.equal(after.submitted.length, before.submitted.length);
  assert.equal(after.viewSubmitted, before.viewSubmitted);
  assert.deepEqual(errors, []);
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

test('crs prop forwards projected views, avoids redundant inline resubmits, and switches back to Mercator', async () => {
  await set({ dot: true, markerLng: 180 });
  await color('#ff00ff');
  // In Mercator the far side of the world still has a finite projected coordinate.
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), true);

  await set({ crs: 'ortho', markerLng: 180 });
  await settle();
  await color('#ff00ff');
  // In Orthographic centered at [0, 0], [180, 0] is on the back hemisphere so Marker hides it.
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), false);

  // Equivalent inline crs objects on unrelated re-renders must not resubmit.
  const before = await stats();
  await set({ tick: 1 });
  await set({ tick: 2 });
  await settle();
  const after = await stats();
  assert.equal(after.submitted.length, before.submitted.length);
  assert.equal(after.viewSubmitted, before.viewSubmitted);

  // Wheel gestures work on the projected grid once presented.
  const zoomBefore = await page.evaluate(() => window.harness.camera().zoom);
  await page.evaluate(() => window.harness.wheel(-150));
  await settle();
  assert.ok((await page.evaluate(() => window.harness.camera().zoom)) > zoomBefore);

  // Switching crs back to undefined restores Mercator.
  await set({ crs: 'none', markerLng: 180 });
  await settle();
  assert.equal(await page.evaluate(() => window.harness.hasMarker()), true);
  assert.deepEqual(errors, []);
});
