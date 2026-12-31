// Replay the same city with an earlier core and the current one. Both use
// the current executor, which still accepts CPU-projected terrain.
import { chromium } from 'playwright-core';
import { createServer } from 'vite';
import { resolve } from 'node:path';

if (!process.argv[2]) throw new Error('Pass the previous ml2drender_wasm.wasm as the first argument');
const baseline = resolve(process.argv[2]);
const server = await createServer({ root: import.meta.dirname, logLevel: 'error', server: { port: 0 } });
await server.listen();
let browser;
try {
  browser = await chromium.launch({
    ...(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' }),
    args: ['--enable-unsafe-webgpu'],
  });
  const page = await browser.newPage();
  await page.route('**/before.wasm', route => route.fulfill({ path: baseline, contentType: 'application/wasm' }));
  await page.goto(new URL('buildings.html', server.resolvedUrls.local[0]).href);
  await page.waitForFunction(() => document.querySelector('#heightValue').textContent === '105 m');
  const results = await page.evaluate(async () => {
    const { Core, loadCore } = await import('/src/core.ts');
    const { Executor } = await import('/src/executor.ts');
    const { style, landscape } = await import('/src/buildings.ts');
    const { view } = await import('/src/scene.ts');
    const grid = landscape(60);
    const init = async url => {
      const core = new Core(await loadCore(url), style, view());
      const gpu = await Executor.create(document.createElement('canvas'));
      core.setTerrain(grid);
      gpu.setGroundLighting(0.7);
      return { core, gpu };
    };
    const before = await init('/before.wasm');
    const after = await init('/ml2drender_wasm.wasm');
    const rows = [];
    const sample = async ({ core, gpu }, camera) => {
      core.setView(camera);
      const frame = core.gpuFrame();
      const n = new DataView(frame.bytes.buffer, frame.bytes.byteOffset).getUint32(0, true);
      const { draws, writes } = JSON.parse(new TextDecoder().decode(frame.bytes.subarray(4, 4 + n)));
      const uploaded = kind => writes.reduce((sum, w) =>
        sum + (draws.some(d => d.mesh === w.mesh && d.kind === kind) ? w.length : 0), 0);
      const triangles = draws.find(d => d.grid)?.pieces.reduce((sum, [, count]) => sum + count / 3, 0);
      gpu.prepare(frame);
      gpu.present();
      const pixels = await gpu.pixels();
      const hits = [];
      const start = performance.now();
      for (let y = 8; y < 512; y += 16) for (let x = 8; x < 512; x += 16) hits.push(gpu.hits(x, y).join());
      return { pixels, hits, time: performance.now() - start, triangles, buildings: uploaded('extrusion'), effects: uploaded('effects') };
    };
    for (const samples of [1, 4]) {
      for (const { gpu } of [before, after]) gpu.setSceneSamples(samples);
      for (const [pitch, bearing] of [[0,0], [25,0], [42,17], [45,90], [60,-37], [60,170]]) {
        const camera = { ...view(), zoom: 16.6, pixelRatio: 2, pitch, bearing };
        const a = await sample(before, camera);
        const b = await sample(after, camera);
        let changed = 0, large = 0, max = 0;
        for (let i = 0; i < a.pixels.length; i += 4) {
          let d = 0;
          for (let j = i; j < i + 4; j++) d = Math.max(d, Math.abs(a.pixels[j] - b.pixels[j]));
          if (d) changed++;
          if (d > 8) large++;
          max = Math.max(max, d);
        }
        rows.push({ samples, pitch, bearing, changed, large, max,
          triangles: b.triangles, buildings: [a.buildings,b.buildings].join(' → '),
          effects: [a.effects,b.effects].join(' → '),
          differentHits: a.hits.filter((v, i) => v !== b.hits[i]).length,
          beforeMs: +a.time.toFixed(2), afterMs: +b.time.toFixed(2) });
      }
    }
    for (const { core, gpu } of [before, after]) {
      core.free();
      gpu.destroy();
    }
    return rows;
  });
  console.table(results);
} finally {
  await browser?.close();
  await server.close();
}
