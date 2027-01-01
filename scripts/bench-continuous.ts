import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {ContinuousRenderer} from '../packages/ml2drender/internal/continuous.ts';
import {trajectory} from '../examples/browser/replay/trajectory.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const assets = join(import.meta.dirname, '../fixtures/render/assets');
const resources = new Map<string, Uint8Array<ArrayBuffer>>();
async function loadResource(url: string) {
  if (!url.startsWith('local://')) throw Error(url);
  if (!resources.has(url)) {
    const file = decodeURIComponent(url.slice(8));
    // Both Regular and Italic are absent from the upstream Berlin fixtures.
    const path = file.replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//, 'glyphs/Noto Sans Regular/');
    resources.set(url, readFileSync(join(assets, path)));
  }
  return resources.get(url)!;
}

// Only the renderer sees this clock. Keep timing independent of machine speed.
let now = 0;
performance.now = () => now;
const frames = [...trajectory()];
for (const name of ['bright', 'basic']) {
  const style = JSON.parse(readFileSync(join(assets, 'styles', name + '-v9.json'), 'utf8'));
  style.sources.maplibre = {type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14};
  const samples = new Map<string, number[]>();
  let peak = 0;
  for (let round = 0; round <= 5; round++) {
    now = 0;
    const r = await ContinuousRenderer.init(style, {wasm, loadResource, cache: {ttlMs: Infinity}, symbolFadeDuration: 180});
    await r.renderView(frames[0].view);
    for (const {phase, view, time} of frames) {
      now = time;
      const start = process.hrtime.bigint();
      await r.renderView(view);
      const ms = Number(process.hrtime.bigint() - start) / 1e6;
      if (!round) continue;
      if (!samples.has(phase)) samples.set(phase, []);
      samples.get(phase)!.push(ms);
    }
    // Linear memory only grows within an instance.
    const owner = r as unknown as {backend: {wasm: {memory: WebAssembly.Memory}}};
    peak = Math.max(peak, owner.backend.wasm.memory.buffer.byteLength);
  }
  for (const [phase, times] of samples) {
    times.sort((a, b) => a - b);
    const percentile = (p: number) => times[Math.ceil(times.length * p) - 1];
    console.log(JSON.stringify({name, phase, frames: times.length, p50Ms: percentile(.50),
      p95Ms: percentile(.95), p99Ms: percentile(.99), peakStyleWasmBytes: peak}));
  }
}
