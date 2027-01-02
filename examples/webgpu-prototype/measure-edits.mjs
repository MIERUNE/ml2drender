// Times from map.update() to the presented frame for several kinds of edits, for createBrowserMap with WebGPU.
// Run: node measure-edits.mjs
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

const server = await createServer({ root: import.meta.dirname, logLevel: 'error', server: { port: 0 } });
await server.listen();
for (const count of [2000, 50_000]) for (const labels of [false, true]) {
  const browser = await chromium.launch({ channel: 'chrome', args: ['--enable-unsafe-webgpu'] });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });
  await page.goto(new URL('tests/edits-measure.html', server.resolvedUrls.local[0]).href);
  await page.waitForFunction(() => window.measure);
  console.log(JSON.stringify({ count, labels, ...await page.evaluate(args => window.measure(...args), [count, labels, 25]) }));
  await browser.close();
}
await server.close();
