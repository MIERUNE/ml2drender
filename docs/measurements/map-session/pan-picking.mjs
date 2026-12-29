// Run from the repository root with Node and two Wasm builds. See pan-regions.md.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { center } from '../../../examples/browser/replay/trajectory.ts';
import { createMapSession, transformMercatorView } from '../../../packages/ml2drender/src/index.ts';

const [base, candidate, assets = 'fixtures/render/assets', mode = 'all', history = 'none'] = process.argv.slice(2);
assert(['none', 'hover', 'candidate-hover'].includes(history));
assert(base && candidate, 'Pass baseline and candidate Wasm paths');
const style = JSON.parse(readFileSync(assets + '/styles/bright-v9.json'));
style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };

async function loadResource(url) {
  assert(url.startsWith('local://'));
  const path = assets + '/' + decodeURIComponent(url.slice(8));
  if (existsSync(path)) return readFileSync(path);
  if (path.includes('/glyphs/')) return readFileSync(assets + '/glyphs/Noto Sans Regular/' + path.split('/').pop());
  return readFileSync(path.replace('@2x', ''));
}

// Each session gets a fresh instance. Track linear-memory capacity, not live heap.
const memories = new WeakMap();
const instantiate = WebAssembly.instantiate.bind(WebAssembly);
WebAssembly.instantiate = async (module, ...args) => {
  const instance = await instantiate(module, ...args);
  memories.set(module, instance.exports.memory);
  return instance;
};

async function compare(pixelRatio, fade, check, queryable = true, zoom = 15.25) {
  const panOrigin = { center, zoom, width: 496, height: 384, pixelRatio };
  const runs = await Promise.all([base, candidate].map(async (file, index) => {
    const wasm = await WebAssembly.compile(readFileSync(file));
    const session = createMapSession({ wasm, immutable: true, reusePixelBuffer: true, queryable,
      progressive: false, symbolFadeDuration: fade, loadResource });
    // Bright does not read hover. Isolate the effect of edit history on the camera and caches.
    const hover = history === 'hover' || (history === 'candidate-hover' && index === 1);
    return { session, wasm, hover, times: [], cpu: [] };
  }));
  let time = 0;
  async function draw(dx, dy, moving, measure) {
    const view = transformMercatorView(panOrigin, { from: [0, 0], to: [dx, dy] });
    const compareFrame = check && (mode !== 'settled' || !moving);
    const outputs = [];
    for (const { session, hover, times, cpu } of runs) {
      const featureState = hover && time === 16
        ? [{ source: 'maplibre', sourceLayer: 'transportation', id: 1, state: { hover: true } }]
        : undefined;
      const before = measure && process.threadCpuUsage();
      const start = performance.now();
      const applied = await session.submit({ style, view, featureState });
      assert.notEqual(applied.status, 'rejected');
      const frame = await session.render(time, moving && mode !== 'time-full' ? { panOrigin } : undefined);
      assert(session.present(frame, () => {}));
      if (measure) {
        times.push(performance.now() - start);
        const { user, system } = process.threadCpuUsage(before);
        cpu.push((user + system) / 1000);
      }
      if (compareFrame) {
        const map = session.presented.getSnapshot();
        const hits = [undefined, [248, 192], [[0, 0], [21, 384]], [[470, 275], [496, 384]]]
          .map(region => JSON.stringify(map.queryRenderedFeatures(region).features));
        outputs.push({ hits, data: Buffer.from(frame.image.data), loading: frame.isLoading, fade: frame.needsRedraw });
      }
    }
    if (compareFrame) {
      const [a, b] = outputs;
      const where = JSON.stringify({ zoom, pixelRatio, fade, dx, dy, time });
      assert(a.data.equals(b.data), 'RGBA ' + where);
      assert.equal(a.loading, false, where);
      assert.equal(b.loading, false, where);
      assert.equal(a.fade, b.fade);
      for (const [i, hits] of a.hits.entries()) assert(hits === b.hits[i], 'query ' + i + ' ' + where);
    }
    time += 16;
  }
  try {
    if (check) {
      await draw(0, 0, false, false);
      for (const x of [0.4, 2.5, 7, 21.8, 28, 43, 65, 114, 135, 45, -5, -37, -90, -34, 20, 8]) {
        await draw(x, x * 0.41, true, false);
      }
      // Move the intersection of the four tiles across both viewport edges.
      for (const [x, y] of [[120, 92], [246, 190], [251, 190], [251, 196], [246, 196], [246, 190], [90, 68]]) {
        await draw(x, y, true, false);
      }
      await draw(90, 68, false, false);
      const MiB = runs.map(({ wasm }) => memories.get(wasm).buffer.byteLength / 2 ** 20);
      console.log({ zoom, pixelRatio, fade, pairs: mode === 'settled' ? 2 : time / 16, MiB });
    } else {
      for (let pass = 0; pass <= 6; pass++) {
        runs.reverse();
        await draw(0, 0, false, false);
        for (let i = 1; i <= 63; i++) await draw(145.32 * i / 63, 56.27 * i / 63, true, pass > 0);
        await draw(145.32, 56.27, false, false);
      }
      for (const { wasm, times, cpu } of runs.reverse()) {
        cpu.sort((a, b) => a - b);
        times.sort((a, b) => a - b);
        const ms = p => +times[Math.ceil(p * times.length) - 1].toFixed(3);
        console.log(JSON.stringify({ pixelRatio, queryable, p50: ms(0.5), p95: ms(0.95), cpu50: cpu[Math.ceil(cpu.length / 2) - 1],
          MiB: memories.get(wasm).buffer.byteLength / 2 ** 20 }));
      }
    }
  } finally {
    for (const { session } of runs) session.dispose();
  }
}
assert(['all', 'check', 'settled', 'time', 'time-full'].includes(mode));
// Use the same fractional camera trajectory without pixel snapping to time full redraws.
const timing = mode === 'time' || mode === 'time-full';
if (!timing) {
  for (const zoom of [15, 15.25, 16, 17.33]) {
    for (const ratio of [1, 1.25, 1.5, 2]) for (const fade of [0, 180]) await compare(ratio, fade, true, true, zoom);
  }
}
if (timing || mode === 'all') {
  for (const ratio of [1, 2]) for (const pick of [true, false]) await compare(ratio, 0, false, pick);
}
