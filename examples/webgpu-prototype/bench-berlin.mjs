// Run from examples/webgpu-prototype after build:wasm and pnpm fixtures.
import { readFileSync } from 'node:fs';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

const tiles = {};
for (const x of [8802, 8803]) {
  for (const y of [5374, 5375]) {
    const name = `14-${x}-${y}.mvt`;
    tiles['local://tiles/' + name] = readFileSync('../../fixtures/render/assets/tiles/' + name, 'base64');
  }
}
const server = await createServer({ logLevel: 'error', server: { host: '127.0.0.1', port: 0 } });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' }),
    args: ['--enable-unsafe-webgpu'],
  });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  page.on('console', msg => { if (msg.type() === 'error') errors.push(msg.text()); });
  // A blank document on Vite's origin. The demo and its scene never start.
  await page.route('**/bench.html', route => route.fulfill({
    contentType: 'text/html', body: '<link rel="icon" href="data:,"><canvas width="1024" height="1024"></canvas>',
  }));
  await page.goto(new URL('bench.html', server.resolvedUrls.local[0]).href);
  const report = await page.evaluate(async tiles => {
    const { Core, loadCore } = await import('/src/core.ts');
    const { Executor } = await import('/src/executor.ts');
    const resources = new Map(Object.entries(tiles).map(([url, base64]) =>
      [url, { bytes: Uint8Array.from(atob(base64), c => c.charCodeAt(0)) }]));
    const style = {
      version: 8,
      sources: { streets: { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 } },
      layers: [
        { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } },
        { id: 'buildings', type: 'fill-extrusion', source: 'streets', 'source-layer': 'building', paint: {
          'fill-extrusion-color': '#dcd9d5', 'fill-extrusion-height': ['+', 4, ['%', ['get', 'osm_id'], 30]],
        } },
      ],
    };
    const view = dx => ({
      center: [(8803 + dx / 1024) / 16384 * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * 5375 / 16384))) * 180 / Math.PI],
      zoom: 15, width: 1024, height: 1024,
    });
    const report = {};
    for (const backend of ['cpu', 'webgpu']) {
      const wasm = await loadCore('/ml2drender_wasm.wasm');
      const gpu = backend === 'webgpu' ? await Executor.create(document.querySelector('canvas')) : null;
      const core = new Core(wasm, style, view(0), false);
      const used = new Set();
      const lookup = url => {
        if (!resources.has(url)) throw new Error('Missing tile ' + url);
        used.add(url);
        return resources.get(url);
      };
      const render = async dx => {
        core.setView(view(dx));
        core.provide(lookup);
        const start = performance.now();
        if (gpu) {
          gpu.prepare(core.gpuFrame());
          gpu.present();
          await gpu.idle();
        } else {
          core.render().hits.free();
        }
        const ms = performance.now() - start;
        if (gpu?.skipped.length) throw new Error(JSON.stringify(gpu.skipped));
        return ms;
      };
      try {
        await render(0);
        if (used.size !== resources.size) throw new Error('Incomplete tile coverage');
        const initialBytes = gpu?.uploaded;
        if (gpu && !initialBytes) throw new Error('Empty building mesh');
        const times = [];
        let firstPanBytes, maxWarmPanBytes = 0, warmUploads = 0;
        for (let i = 1; i <= 36; i++) {
          const ms = await render(i * 2);
          if (i === 1) firstPanBytes = gpu?.uploaded;
          if (i > 5) {
            times.push(ms);
            if (gpu?.uploaded) warmUploads++;
            maxWarmPanBytes = Math.max(maxWarmPanBytes, gpu?.uploaded ?? 0);
          }
        }
        times.sort((a, b) => a - b);
        report[backend] = { medianMs: +times[15].toFixed(2), p90Ms: +times[27].toFixed(2),
          ...(gpu && { initialBytes, firstPanBytes, warmUploads, maxWarmPanBytes, adapter: gpu.info.architecture }) };
      } finally {
        gpu?.destroy();
        core.free();
      }
    }
    return report;
  }, tiles);
  if (errors.length) throw new Error(errors.join('\n'));
  console.table(report);
} finally {
  await browser?.close();
  await server.close();
}
