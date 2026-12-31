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
      window.writeCount++;
      const [, , data, offset = 0, length] = args;
      const unit = data.BYTES_PER_ELEMENT ?? 1;
      window.written += length == null ? data.byteLength - offset * unit : length * unit;
      return send.apply(this, args);
    };
  });
  const passes = process.argv.includes('--passes');
  if (passes) await page.addInitScript(instrumentPasses);
  const url = new URL('buildings.html', server.resolvedUrls.local[0]);
  if (process.argv.includes('--dense')) url.searchParams.set('dense', '1');
  await page.goto(url.href);
  await page.waitForFunction(() => document.querySelector('#heightValue').textContent === '105 m');
  if (passes) {
    await measurePasses(page);
  } else if (process.argv.includes('--samples')) {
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
  const out = await page.evaluate(async ({ queue, local }) => {
    const results = {};
    const sliders = [['pitch', 30], ['height', 90], ['hill', 42], ['road', 3], ['lighting', 70],
      ['rise', 3], ['direction', 50], ['shadow', 20], ['wall', 30], ['ground', 30], ['groundRadius', 3], ['bearing', 15]];
    // A DEM update can change just one sample. Keep the camera fixed and
    // resend the complete grid without regenerating the synthetic hills.
    let core, gpu, grid, sample;
    if (local) {
      const { Core, loadCore } = await import('/src/core.ts');
      const { Executor } = await import('/src/executor.ts');
      const { style, landscape } = await import('/src/buildings.ts');
      const { view } = await import('/src/scene.ts');
      core = new Core(await loadCore('/ml2drender_wasm.wasm'), style,
        { ...view(), zoom: 16.6, pitch: 42, bearing: 17, pixelRatio: 2 });
      gpu = await Executor.create(document.createElement('canvas'));
      grid = landscape(60);
      sample = Math.floor(grid.elevations.length / 2) - 6 * grid.columns - 6;
    }
    for (const [id, start] of local ? [['local', 30]] : sliders) {
      const slider = document.getElementById(id);
      const rows = [];
      for (let i = 0; i < 41; i++) {
        await new Promise(requestAnimationFrame);
        window.written = window.writeCount = 0;
        const value = start + (i % (id === 'road' ? 10 : 20));
        if (local) grid.elevations[sample] = value;
        else slider.value = String(value);
        const before = performance.now();
        if (local) gpu.change(core, () => core.setTerrain(grid));
        else slider.dispatchEvent(new Event('input'));
        const ms = performance.now() - before;
        if (queue) await window.mapQueue.onSubmittedWorkDone();
        if (i >= 10) rows.push([ms, window.written, performance.now() - before, window.writeCount]);
      }
      const median = j => rows.map(row => row[j]).sort((a, b) => a - b)[15];
      results[id] = { milliseconds: +median(0).toFixed(2), bytes: median(1), writes: median(3),
        ...(queue ? { throughQueueMs: +median(2).toFixed(2) } : {}) };
    }
    core?.free();
    gpu?.destroy();
    return results;
  }, { queue: process.argv.includes('--queue'), local: process.argv.includes('--local') });
  console.log('Medians of 31 updates after 10 warm-ups');
  console.table(out);
}

// Request timestamps only in this benchmark. Resolve after each input so
// ordinary frames never have to allocate a query set or wait for a readback.
function instrumentPasses() {
  const request = GPUAdapter.prototype.requestDevice;
  GPUAdapter.prototype.requestDevice = async function (descriptor = {}) {
    if (!this.features.has('timestamp-query')) return request.call(this, descriptor);
    const device = await request.call(this, {
      ...descriptor, requiredFeatures: [...(descriptor.requiredFeatures ?? []), 'timestamp-query'],
    });
    const count = 64;
    const queries = device.createQuerySet({ type: 'timestamp', count });
    const resolve = device.createBuffer({ size: count * 8, usage: GPUBufferUsage.QUERY_RESOLVE | GPUBufferUsage.COPY_SRC });
    const read = device.createBuffer({ size: count * 8, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ });
    let labels;
    for (const method of ['beginRenderPass', 'beginComputePass']) {
      const begin = GPUCommandEncoder.prototype[method];
      GPUCommandEncoder.prototype[method] = function (pass = {}) {
        if (!labels) return begin.call(this, pass);
        const i = labels.length * 2;
        if (i >= count) throw new Error('Too many passes for the timestamp query set');
        labels.push(pass.label || 'other');
        return begin.call(this, { ...pass, timestampWrites: {
          querySet: queries, beginningOfPassWriteIndex: i, endOfPassWriteIndex: i + 1,
        } });
      };
    }
    window.timePasses = async draw => {
      labels = [];
      draw();
      const names = labels;
      labels = undefined;
      if (!names.length) throw new Error('The input did not draw a frame');
      const encoder = device.createCommandEncoder();
      const size = names.length * 16;
      encoder.resolveQuerySet(queries, 0, names.length * 2, resolve, 0);
      encoder.copyBufferToBuffer(resolve, 0, read, 0, size);
      device.queue.submit([encoder.finish()]);
      await read.mapAsync(GPUMapMode.READ, 0, size);
      const times = new BigUint64Array(read.getMappedRange(0, size));
      const result = {};
      for (const [i, name] of names.entries()) {
        const ns = times[2 * i + 1] - times[2 * i];
        result[name] = (result[name] ?? 0) + Number(ns) / 1000;
      }
      read.unmap();
      return result;
    };
    return device;
  };
}

async function measurePasses(page) {
  const rows = await page.evaluate(async () => {
    if (!window.timePasses) throw new Error('This adapter does not offer timestamp-query');
    const rows = [];
    for (const [id, initial] of [['height', 90], ['pitch', 35], ['road', 3], ['lighting', 70], ['hill', 42], ['wall', 30]]) {
      const slider = document.getElementById(id);
      const totals = {};
      for (let i = 0; i < 60; i++) {
        slider.value = String(initial + i % 4);
        const frame = await window.timePasses(() => slider.dispatchEvent(new Event('input')));
        if (i < 10) continue;
        for (const [pass, us] of Object.entries(frame)) totals[pass] = (totals[pass] ?? 0) + us;
      }
      rows.push({ id, ...Object.fromEntries(Object.entries(totals).map(([k, us]) => [k, +(us / 50).toFixed(1)])) });
    }
    return rows;
  });
  console.log('Mean GPU µs per input over 50 frames after 10 warm-ups. A missing pass was skipped.');
  console.table(rows);
}
