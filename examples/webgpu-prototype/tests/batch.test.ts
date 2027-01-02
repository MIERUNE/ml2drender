import assert from 'node:assert/strict';
import { test } from 'node:test';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';
import type { compare } from './batch.ts';

test('a sparse edit in a projected batch matches a fresh WebGPU frame', async t => {
  const server = await createServer({ root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 } });
  t.after(() => server.close());
  await server.listen();
  const { CHROME } = process.env;
  const browser = await chromium.launch({
    ...(CHROME ? { executablePath: CHROME } : { channel: 'chrome' }), args: ['--enable-unsafe-webgpu'],
  });
  t.after(() => browser.close());
  const page = await browser.newPage();
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(String(error)));
  page.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await page.goto(new URL('tests/batch.html', server.resolvedUrls!.local[0]).href);
  await page.waitForFunction(() => 'compare' in window, null, { timeout: 20000 });
  const frames = await page.evaluate(() => (window as unknown as { compare: typeof compare }).compare());
  assert.deepEqual(errors, []);
  assert.deepEqual(frames.map(f => f.name), ['first', 'pan', 'zoom', 'turn', 'dense', 'edit', 'drag', 'undo']);
  for (const frame of frames) {
    t.diagnostic(JSON.stringify(frame));
    assert.ok(frame.direct.ink > 100000, 'empty CPU batch');
    assert.ok(frame.direct.far < 64, 'too many pixels differ from the untiled CPU render by more than 32');
    assert.ok(frame.batch.ink > 100000, 'empty CPU reference');
    // Antialiased edges in tiles and in the uncut polygons round differently.
    assert.ok(frame.batch.far < 500, 'too many pixels differ from the tiled CPU render by more than 32');
  }
});
