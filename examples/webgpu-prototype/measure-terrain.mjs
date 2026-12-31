import { chromium } from 'playwright-core';
import { createServer } from 'vite';

// Time the synchronous input handler and count bytes passed to writeBuffer.
// Neither number measures presentation or GPU completion.
const server = await createServer({ root: import.meta.dirname, logLevel: 'error', server: { port: 0 } });
await server.listen();
let browser;
try {
  browser = await chromium.launch({
    ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' }),
    args: ['--enable-unsafe-webgpu'],
  });
  const page = await browser.newPage();
  await page.addInitScript(() => {
    const send = GPUQueue.prototype.writeBuffer;
    GPUQueue.prototype.writeBuffer = function (...args) {
      const [, , data, offset = 0, length] = args;
      const unit = data.BYTES_PER_ELEMENT ?? 1;
      window.written += length == null ? data.byteLength - offset * unit : length * unit;
      return send.apply(this, args);
    };
  });
  await page.goto(new URL('buildings.html', server.resolvedUrls.local[0]).href);
  await page.waitForFunction(() => document.querySelector('#heightValue').textContent === '105 m');
  const out = await page.evaluate(async () => {
    const results = {};
    for (const [id, start] of [['pitch', 30], ['height', 90], ['hill', 42], ['road', 3], ['lighting', 70],
      ['rise', 3], ['direction', 50], ['shadow', 20], ['wall', 30], ['ground', 30]]) {
      const slider = document.getElementById(id);
      const rows = [];
      for (let i = 0; i < 41; i++) {
        await new Promise(requestAnimationFrame);
        window.written = 0;
        slider.value = String(start + (i % (id === 'road' ? 10 : 20)));
        const before = performance.now();
        slider.dispatchEvent(new Event('input'));
        const ms = performance.now() - before;
        if (i >= 10) rows.push([ms, window.written]);
      }
      const median = j => rows.map(row => row[j]).sort((a, b) => a - b)[15];
      results[id] = { milliseconds: +median(0).toFixed(2), bytes: median(1) };
    }
    return results;
  });
  console.log('Medians of 31 updates per slider after 10 warm-ups');
  console.table(out);
} finally {
  await browser?.close();
  await server.close();
}
