// Node 26. Both Wasm builds and the JS host must use the same GPU frame format.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import * as host from '../../packages/ml2drender/src/wasm-memory.ts';

const files = process.argv.slice(2);
if (files.length !== 2) throw new Error('Usage: node raster-textures.mjs before.wasm after.wasm');
const modules = files.map(file => new WebAssembly.Module(readFileSync(file)));
const style = JSON.stringify({
  version: 8,
  sources: { r: { type: 'raster', tiles: ['local://r/{z}/{x}/{y}'], tileSize: 256 } },
  layers: [{ id: 'r', type: 'raster', source: 'r' }],
});
const camera = [0, 2, 0, 960, 960, 1, 0, 0]; // After longitude. A pan of one degree keeps all 16 tiles.
const cpu = () => {
  const { user, system } = process.threadCpuUsage();
  return user + system;
};

function instance(module) {
  const memory = host.createWasmMemory(module);
  return new WebAssembly.Instance(module, { env: { memory }, ml2drender: { word_starts: () => 0 } }).exports;
}

function sample(w, pixels, gpu, checkOutput) {
  const r = host.withText(w, style, (p, n) => w.renderer_new(p, n, 0, ...camera));
  host.check(w, r);
  const frames = [];
  const draw = () => {
    const start = cpu();
    const ok = gpu ? w.renderer_gpu_frame(r) : w.renderer_render(r, 0);
    const elapsed = cpu() - start;
    host.check(w, ok);
    if (checkOutput) {
      const bytes = gpu && host.gpuFrameOutput
        ? host.gpuFrameOutput(w)
        : host.withOutput(w, bytes => bytes.slice());
      assert(bytes.length > 0);
      if (gpu) {
        const n = new DataView(bytes.buffer, bytes.byteOffset).getUint32(0, true);
        const header = JSON.parse(host.decoder.decode(bytes.subarray(4, 4 + n)));
        assert.equal(header.images.length, frames.length ? 0 : 16);
        assert(header.images.every(image => image.width === 256 && image.height === 256));
      } else {
        assert.equal(bytes.length, 960 * 960 * 4);
      }
      frames.push(bytes);
    } else {
      w.clear_out();
    }
    return elapsed;
  };
  const start = cpu();
  // A nonempty response distinguishes a decoded tile from HTTP 204.
  host.withBytes(w, Uint8Array.of(1), (p, n) => {
    assert.equal(w.renderer_needs(r), 16);
    for (const url of host.outputText(w).split('\n')) {
      host.withText(w, url, (u, l) => host.withBytes(w, pixels, (rgba, len) =>
        w.renderer_provide_decoded(r, u, l, p, n, rgba, len, 512, 512)));
    }
  });
  assert.equal(w.renderer_needs(r), 0);
  const provide = cpu() - start;
  const first = draw();
  const memory = w.memory.buffer.byteLength;
  host.check(w, w.renderer_set_view(r, 1, ...camera));
  assert.equal(w.renderer_needs(r), 0);
  const pan = draw();
  w.renderer_free(r);
  return { provide, first, pan, memory, frames };
}

for (const gpu of [false, true]) for (const opaque of [true, false]) {
  const pixels = new Uint8Array(512 * 512 * 4);
  for (let i = 0; i < 512 * 512; i++) {
    pixels.set([i * 57, i, i >> 9, opaque ? 255 : i ^ (i >> 3)], 4 * i);
  }
  const builds = modules.map(instance);
  const samples = [[], []];
  for (let round = 0; round < 51; round++) {
    const pair = [];
    for (const k of [round % 2, 1 - round % 2]) {
      pair[k] = sample(builds[k], pixels, gpu, round === 0);
      if (round >= 10) samples[k].push(pair[k]);
    }
    if (!round) {
      assert.deepEqual(pair[0].frames, pair[1].frames);
      console.log(gpu ? 'WebGPU' : 'CPU', opaque ? 'opaque' : 'translucent', 'first frame Wasm bytes', pair.map(s => s.memory));
    }
  }
  for (const key of ['provide', 'first', 'pan']) {
    const median = samples.map(rows => rows.map(r => r[key]).sort((a, b) => a - b)[rows.length >> 1]);
    console.log(key, 'median thread CPU µs', median);
  }
}
