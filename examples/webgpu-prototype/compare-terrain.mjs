// Keep each private frame format paired with the executor that understands it.
import { chromium } from 'playwright-core';
import { build, createServer } from 'vite';
import { resolve } from 'node:path';

if (!process.argv[2]) throw new Error('Pass the previous examples/webgpu-prototype directory as the first argument');
const root = resolve(process.argv[2]);
const baseline = resolve(root, 'public/ml2drender_wasm.wasm');
const previous = await build({
  root, configFile: false, envFile: false, logLevel: 'error',
  build: { write: false, target: 'esnext', lib: { entry: resolve(root, 'src/executor.ts'), formats: ['es'] } },
});
const executor = (Array.isArray(previous) ? previous[0] : previous).output[0].code;
// Isolate the timing page for finer performance.now() resolution in Chrome.
const pitchOnly = process.argv.includes('--pitch');
const headers = pitchOnly ? {
  'Cross-Origin-Opener-Policy': 'same-origin',
  'Cross-Origin-Embedder-Policy': 'require-corp',
} : undefined;
const server = await createServer({ root: import.meta.dirname, logLevel: 'error', server: { port: 0, headers, hmr: false } });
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
  await page.route('**/before.wasm', route => route.fulfill({ path: baseline, contentType: 'application/wasm' }));
  const url = new URL('buildings.html', server.resolvedUrls.local[0]);
  if (process.argv.includes('--dense')) url.searchParams.set('dense', '1');
  await page.goto(url.href);
  await page.waitForFunction(() => document.querySelector('#heightValue').textContent === '105 m');
  const results = await page.evaluate(async ({ edits, wall, hill, stages, pitchOnly }) => {
    const { Core, loadCore } = await import('/src/core.ts');
    const { Executor } = await import('/src/executor.ts');
    const { style, landscape } = await import('/src/buildings.ts');
    const { view } = await import('/src/scene.ts');
    const grid = landscape(60);
    // The paired updates are serial. Capture the boundary before Core copies
    // the frame and takes its hit index, without instrumenting the Wasm build.
    let generating, generated, edited, encoded, prepared;
    const init = async (url, Renderer) => {
      const wasm = await loadCore(url);
      const core = new Core(stages ? {
        ...wasm,
        renderer_gpu_frame_pitched(...args) {
          const ok = wasm.renderer_gpu_frame_pitched(...args);
          encoded = performance.now();
          return ok;
        },
      } : wasm, style, view());
      const gpu = await Renderer.create(document.createElement('canvas'));
      core.setTerrain(grid);
      gpu.setGroundLighting(0.7);
      return { core, gpu, memory: wasm.memory };
    };
    const before = await init('/before.wasm', (await import('/before.js')).Executor);
    const after = await init('/ml2drender_wasm.wasm', Executor);
    const rows = [];
    const setWall = (core, value) => core.edit(['tower', 'blocks'].map(id => ({
      type: 'paint', id, property: 'fill-extrusion-ambient-occlusion-wall-intensity', value,
    })));
    if (edits) {
      // Keep both builds in the same tab and alternate which one goes first.
      // Only the renderer under test submits work during a timed update.
      const camera = { ...view(), zoom: 16.6, pixelRatio: 2, pitch: 42, bearing: 17 };
      const actions = {
        pitch: (core, i) => core.setView({ ...camera, pitch: 30 + i % 20 }),
        hill: (core, i) => {
          if (stages) generating = performance.now();
          const grid = landscape(42 + i % 20);
          if (stages) generated = performance.now();
          core.setTerrain(grid);
        },
        wall: (core, i) => setWall(core, (30 + i % 20) / 100),
      };
      const median = v => {
        v.sort((a, b) => a - b);
        const mid = v.length / 2;
        return +((v[mid - 1] + v[mid]) / 2).toFixed(pitchOnly ? 3 : 2);
      };
      const warmup = pitchOnly ? 40 : 10, samples = pitchOnly ? 200 : 40;
      for (const [operation, change] of Object.entries(actions)) {
        if (pitchOnly && operation !== 'pitch') continue;
        const times = [[], []], done = [[], []], bytes = [[], []], writes = [[], []], frames = [[], []];
        const breakdown = [[], []];
        for (let i = 0; i < warmup + samples; i++) {
          for (const j of i % 2 ? [1, 0] : [0, 1]) {
            await new Promise(requestAnimationFrame);
            const { core, gpu } = j ? after : before;
            let frame;
            const source = { gpuFrame() {
              if (stages) edited = performance.now();
              frame = core.gpuFrame();
              if (stages) prepared = performance.now();
              return frame;
            } };
            const start = performance.now();
            gpu.change(source, () => change(core, i));
            const sent = performance.now();
            await gpu.idle();
            const completed = performance.now();
            if (i >= warmup) {
              times[j].push(sent - start);
              done[j].push(completed - start);
              if (pitchOnly || (stages && operation === 'hill')) {
                const input = pitchOnly ? [edited - start] : [generated - generating, edited - generated];
                breakdown[j].push([...input, encoded - edited, prepared - encoded,
                  sent - prepared, completed - sent, ...(pitchOnly ? [] : [completed - generated])]);
              }
              bytes[j].push(gpu.uploaded);
              // Decode the write list outside both timed intervals.
              const data = frame.bytes;
              frames[j].push(data.byteLength); // Header and payload crossing the Wasm boundary.
              const n = new DataView(data.buffer, data.byteOffset).getUint32(0, true);
              writes[j].push(JSON.parse(new TextDecoder().decode(data.subarray(4, 4 + n))).writes.length);
            }
          }
        }
        if (breakdown[0].length) {
          const names = pitchOnly ? ['release hits and set view'] : ['landscape', 'setTerrain'];
          names.push('Wasm frame', 'copy and hits', 'submit', 'queue wait');
          if (!pitchOnly) names.push('grid ready to done');
          names.forEach((name, k) => rows.push({ operation: name,
            beforeMs: median(breakdown[0].map(t => t[k])), afterMs: median(breakdown[1].map(t => t[k])) }));
        }
        rows.push({ operation, beforeMs: median(times[0]), afterMs: median(times[1]),
          beforeQueueMs: median(done[0]), afterQueueMs: median(done[1]),
          beforePayload: median(bytes[0]), afterPayload: median(bytes[1]),
          beforeWrites: median(writes[0]), afterWrites: median(writes[1]),
          beforeFrame: median(frames[0]), afterFrame: median(frames[1]),
          // Linear memory at the end of this sequence, including all preceding operations.
          ...(stages ? { beforeMiB: before.memory.buffer.byteLength / 2 ** 20,
            afterMiB: after.memory.buffer.byteLength / 2 ** 20 } : {}) });
      }
    }
    const sample = async ({ core, gpu }, camera, intensity) => {
      if (camera) core.setView(camera);
      if (intensity != null) setWall(core, intensity);
      const frame = core.gpuFrame();
      const n = new DataView(frame.bytes.buffer, frame.bytes.byteOffset).getUint32(0, true);
      const { draws, writes } = JSON.parse(new TextDecoder().decode(frame.bytes.subarray(4, 4 + n)));
      const uploaded = kind => writes.reduce((sum, w) =>
        sum + (draws.some(d => d.kind === kind && (d.mesh === w.mesh || d.wall?.mesh === w.mesh)) ? w.length : 0), 0);
      const triangles = draws.find(d => d.grid)?.pieces.reduce((sum, [, count]) => sum + count / 3, 0);
      gpu.prepare(frame);
      gpu.present();
      const pixels = await gpu.pixels();
      const hits = [];
      const start = performance.now();
      for (let y = 8; y < 512; y += 16) for (let x = 8; x < 512; x += 16) hits.push(gpu.hits(x, y).join());
      return { pixels, hits, time: performance.now() - start, triangles, buildings: uploaded('extrusion'), effects: uploaded('effects') };
    };
    if (!edits) for (const samples of [1, 4]) {
      for (const { gpu } of [before, after]) gpu.setSceneSamples(samples);
      const poses = hill ? [60, 42, 43, 60, 61, 60].map(h => [42, 17, undefined, h])
        : wall ? [0.75, 0.01, 0.3, 0.5, 0.99, 1, 0, 0.75].map(i => [42, 17, i])
        : [[0,0], [25,0], [42,17], [45,90], [60,-37], [60,170]];
      for (const [pitch, bearing, intensity, height] of poses) {
        if (hill) {
          const terrain = landscape(height);
          before.core.setTerrain(terrain);
          after.core.setTerrain(terrain);
        }
        const camera = !(wall || hill) || !rows.length
          ? { ...view(), zoom: 16.6, pixelRatio: 2, pitch, bearing } : undefined;
        const a = await sample(before, camera, intensity);
        const b = await sample(after, camera, intensity);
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
        rows.push({ samples, pitch, bearing, ...(hill ? { height } : wall ? { intensity } : {}), changed, large, max,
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
  }, {
    pitchOnly,
    edits: pitchOnly || process.argv.includes('--edits') || process.argv.includes('--stages'),
    stages: pitchOnly || process.argv.includes('--stages'),
    wall: process.argv.includes('--wall'), hill: process.argv.includes('--hill'),
  });
  if (errors.length) throw new Error(errors.join('\n'));
  console.table(results);
} finally {
  await browser?.close();
  await server.close();
}
