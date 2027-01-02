// One page with the harness in Chrome with WebGPU for each test file. Set CHROME to use another executable.
import assert from 'node:assert/strict';
import { after, before } from 'node:test';
import { chromium, type Browser, type Page } from 'playwright-core';
import { createServer, type ViteDevServer } from 'vite';
import type { Tests } from './harness.ts';

let server: ViteDevServer;
export let browser: Browser, page: Page;
/** What the page reported. */
export const errors: string[] = [];

before(async () => {
  server = await createServer({ root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 } });
  await server.listen();
  const { CHROME } = process.env;
  browser = await chromium.launch({
    ...(CHROME ? { executablePath: CHROME } : { channel: 'chrome' }), args: ['--enable-unsafe-webgpu'],
  });
  page = await browser.newPage();
  page.on('pageerror', error => errors.push(String(error)));
  page.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await page.goto(new URL('tests/harness.html', server.resolvedUrls!.local[0]).href);
  await page.waitForFunction(() => window.tests);
});
after(async () => {
  await browser?.close();
  await server?.close();
});

/** Run a function of harness.ts in the page. */
export function run<K extends keyof Tests>(name: K, ...args: Parameters<Tests[K]>): Promise<Awaited<ReturnType<Tests[K]>>> {
  return page.evaluate(([name, args]) => (window.tests[name as K] as (...a: unknown[]) => Promise<never>)(...args as unknown[]),
    [name, args] as const);
}
/** Triangle edges can round differently on a GPU. Interiors may differ by one step of a channel. */
export function same(d: { pixels: number; max: number; hits: boolean }, edge = 40) {
  assert.ok(d.hits, 'ordered hits differ');
  assert.ok(d.pixels <= edge, `${d.pixels} pixels differ, by up to ${d.max}`);
}
