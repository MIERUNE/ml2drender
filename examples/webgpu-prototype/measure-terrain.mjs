import { chromium } from 'playwright-core';
import { createServer } from 'vite';


// Time the synchronous input handler and count bytes passed to writeBuffer.
// --queue also waits for GPU completion. Neither timing measures presentation.
if (process.argv.includes('--wasm')) throw new Error('Run this script in each checkout with its own Wasm and executor');
const server = await createServer({ root: import.meta.dirname, logLevel: 'error', server: { port: 0 } });
await server.listen();
let browser;
try {
  browser = await chromium.launch({
    ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' }),
    args: ['--enable-unsafe-webgpu'],
  });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  page.on('console', m => { if (m.type() === 'error') errors.push(m.text()); });
  await page.addInitScript(() => {
    const send = GPUQueue.prototype.writeBuffer;
    GPUQueue.prototype.writeBuffer = function (...args) {
      window.mapQueue = this;
      const [, , data, offset = 0, length] = args;
      const unit = data.BYTES_PER_ELEMENT ?? 1;
      window.written += length == null ? data.byteLength - offset * unit : length * unit;
      return send.apply(this, args);
    };
  });
  const url = new URL('buildings.html', server.resolvedUrls.local[0]);
  if (process.argv.includes('--dense')) url.searchParams.set('dense', '1');
  await page.goto(url.href);
  await page.waitForFunction(() => document.querySelector('#heightValue').textContent === '105 m');
  if (process.argv.includes('--samples')) {
    const samples = await page.evaluate(async () => {
      const set = (id, value, event = 'change') => {
        const control = document.getElementById(id);
        control.value = String(value);
        control.dispatchEvent(new Event(event));
      };
      const configurations = [[1, 1], [1, 4], [2, 1], [2, 4]];
      const readings = {};
      for (const order of [configurations, configurations.toReversed()]) {
        for (const [ratio, count] of order) {
          set('ratio', ratio);
          set('samples', count);
          await window.mapQueue.onSubmittedWorkDone();
          for (const moving of [false, true]) {
            const key = (moving ? 'pitch' : 'redraw') + ' / ' + 512 * ratio + ' px / ' + count + 'x';
            const rows = readings[key] ??= [];
            for (let i = 0; i < 25; i++) {
              await new Promise(requestAnimationFrame);
              const start = performance.now();
              // The lighting slider redraws the presented frame without changing geometry.
              if (moving) set('pitch', 42 + i % 2, 'input');
              else set('lighting', 100, 'input');
              const sent = performance.now();
              await window.mapQueue.onSubmittedWorkDone();
              if (i >= 5) rows.push([sent - start, performance.now() - start]);
            }
          }
        }
      }
      return Object.fromEntries(Object.entries(readings).map(([key, rows]) => {
        const median = j => {
          const sorted = rows.map(r => r[j]).sort((a, b) => a - b);
          return +((sorted[19] + sorted[20]) / 2).toFixed(2);
        };
        return [key, { submitMs: median(0), throughQueueMs: median(1) }];
      }));
    });
    console.table(samples);
  } else {
    await measureSliders(page);
  }
  if (errors.length) throw new Error(errors.join('\n'));
} finally {
  await browser?.close();
  await server.close();
}

async function measureSliders(page) {
  const out = await page.evaluate(async queue => {
    const results = {};
    for (const [id, start] of [['pitch', 30], ['height', 90], ['hill', 42], ['road', 3], ['lighting', 70],
      ['rise', 3], ['direction', 50], ['shadow', 20], ['wall', 30], ['ground', 30], ['groundRadius', 3], ['bearing', 15]]) {
      const slider = document.getElementById(id);
      const rows = [];
      for (let i = 0; i < 41; i++) {
        await new Promise(requestAnimationFrame);
        window.written = 0;
        slider.value = String(start + (i % (id === 'road' ? 10 : 20)));
        const before = performance.now();
        slider.dispatchEvent(new Event('input'));
        const ms = performance.now() - before;
        if (queue) await window.mapQueue.onSubmittedWorkDone();
        if (i >= 10) rows.push([ms, window.written, performance.now() - before]);
      }
      const median = j => rows.map(row => row[j]).sort((a, b) => a - b)[15];
      results[id] = { milliseconds: +median(0).toFixed(2), bytes: median(1),
        ...(queue ? { throughQueueMs: +median(2).toFixed(2) } : {}) };
    }
    return results;
  }, process.argv.includes('--queue'));
  console.log('Medians of 31 updates per slider after 10 warm-ups');
  console.table(out);
}
