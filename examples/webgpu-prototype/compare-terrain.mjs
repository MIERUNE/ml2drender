// Keep each private frame format paired with the executor that understands it.
import { chromium } from 'playwright-core';
import { build, createServer } from 'vite';
import { resolve } from 'node:path';

if (!process.argv[2]) throw new Error('Pass the previous examples/webgpu-prototype directory as the first argument');
const modes = ['--wall', '--hill', '--edits'].filter(flag => process.argv.includes(flag));
if (modes.length > 1) throw new Error('Choose only one of --wall, --hill and --edits');
const root = resolve(process.argv[2]);
const baseline = resolve(root, 'public/ml2drender_wasm.wasm');
// The Wasm output may be a byte buffer or a list of pieces. Each build
// needs its own reader as well as the executor for its draw commands.
async function previousModule(name) {
  const previous = await build({
    root, configFile: false, envFile: false, logLevel: 'error',
    build: { write: false, target: 'esnext', lib: { entry: resolve(root, `src/${name}.ts`), formats: ['es'] } },
  });
  return (Array.isArray(previous) ? previous[0] : previous).output[0].code;
}
const executor = await previousModule('executor');
const reader = await previousModule('core');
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
  await page.route('**/before.js', route => route.fulfill({ body: executor, contentType: 'text/javascript' }));
  await page.route('**/reader.js', route => route.fulfill({ body: reader, contentType: 'text/javascript' }));
  await page.route('**/before.wasm', route => route.fulfill({ path: baseline, contentType: 'application/wasm' }));
  const url = new URL('buildings.html', server.resolvedUrls.local[0]);
  if (process.argv.includes('--dense')) url.searchParams.set('dense', '1');
  await page.goto(url.href);
  await page.waitForFunction(() => document.querySelector('#heightValue').textContent === '105 m');
  const results = await page.evaluate(async mode => {
    const current = await import('/src/core.ts');
    const { Executor } = await import('/src/executor.ts');
    const { style, landscape } = await import('/src/buildings.ts');
    const { view } = await import('/src/scene.ts');
    const grid = landscape(60);
    const init = async (url, { Core, loadCore }, Renderer) => {
      const core = new Core(await loadCore(url), style, view());
      const gpu = await Renderer.create(document.createElement('canvas'));
      core.setTerrain(grid);
      gpu.setGroundLighting(0.7);
      return { core, gpu };
    };
    const before = await init('/before.wasm', await import('/reader.js'), (await import('/before.js')).Executor);
    const after = await init('/ml2drender_wasm.wasm', current, Executor);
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
    const steps = mode === '--wall' ? [0.75, 0.01, 0.3, 0.5, 0.99, 1, 0, 0.75].map(wall => ({ wall }))
      : mode === '--hill' ? [60, 42, 43, 60, 61, 60].map(hill => ({ hill }))
      : mode === '--edits' ? [
      { hill: 60, wall: 0.75 }, { hill: 43 }, { hill: 79 }, { hill: 0 }, { hill: 60 },
      { wall: 0.3 }, { wall: 0.8 }, { wall: 0 }, { wall: 0.75 },
      { direction: 27 }, { direction: 119 },
      { local: 30 }, { local: -25 }, { local: 0 }, { direction: 45, local: 15 },
    ] : [[0,0], [25,0], [42,17], [45,90], [60,-37], [60,170]].map(([pitch, bearing]) => ({ pitch, bearing }));
    for (const samples of [1, 4]) {
      for (const { gpu } of [before, after]) gpu.setSceneSamples(samples);
      for (const step of steps) {
        const { pitch = 42, bearing = 17, hill, wall, direction, local } = step;
        if (mode) {
          const terrain = hill != null ? landscape(hill) : local != null ? landscape(60) : null;
          if (local != null) {
            const middle = Math.floor(terrain.elevations.length / 2);
            terrain.elevations[middle - 6 * terrain.columns - 6] += local;
          }
          for (const { core } of [before, after]) {
            if (terrain) core.setTerrain(terrain);
            if (wall != null) core.edit(['blocks', 'tower'].map(id => ({
              type: 'paint', id, property: 'fill-extrusion-ambient-occlusion-wall-intensity', value: wall,
            })));
            if (direction != null) core.edit(['blocks', 'tower'].map(id => ({
              type: 'layout', id, property: 'fill-extrusion-roof-direction', value: direction,
            })));
          }
        }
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
        // The integer CSS probe can fall exactly on a building edge.
        // Check the adjacent device pixel centers separately at DPR 2.
        let adjacentHitDifferences = 0;
        const differences = [];
        for (let i = 0; i < a.hits.length; i++) {
          if (a.hits[i] === b.hits[i]) continue;
          const x = 8 + (i % 32) * 16, y = 8 + Math.floor(i / 32) * 16;
          differences.push([x, y, a.hits[i], b.hits[i]]);
          for (const u of [x - 0.25, x + 0.25]) for (const v of [y - 0.25, y + 0.25]) {
            if (before.gpu.hits(u, v).join() !== after.gpu.hits(u, v).join()) adjacentHitDifferences++;
          }
        }
        const input = mode === '--edits' ? { input: JSON.stringify(step) }
          : { pitch, bearing, ...(wall != null ? { intensity: wall } : hill != null ? { height: hill } : {}) };
        rows.push({ samples, ...input, changed, large, max,
          triangles: b.triangles, buildings: [a.buildings,b.buildings].join(' → '),
          effects: [a.effects,b.effects].join(' → '),
          differentHits: differences.length, adjacentHitDifferences,
          firstMismatch: differences.length ? JSON.stringify(differences[0]) : '',
          beforeMs: +a.time.toFixed(2), afterMs: +b.time.toFixed(2) });
      }
    }
    for (const { core, gpu } of [before, after]) {
      core.free();
      gpu.destroy();
    }
    return rows;
  }, modes[0] ?? null);
  if (errors.length) throw new Error(errors.join('\n'));
  if (process.argv.includes('--json')) console.log(JSON.stringify(results));
  else console.table(results);
} finally {
  await browser?.close();
  await server.close();
}
