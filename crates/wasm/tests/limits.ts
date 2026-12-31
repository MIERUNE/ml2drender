// Exercise the actual linked module and its exported ABI without a browser.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const path = process.argv[2] ?? resolve(import.meta.dirname, '../../../packages/ml2drender/wasm/ml2drender_wasm.wasm');
const module = new WebAssembly.Module(readFileSync(path));
const initial = WebAssembly.Module.exports(module).some(e => e.name === 'style_compile_with_local_glyphs') ? 80 : 24;
function check(max: number) {
  const memory = new WebAssembly.Memory({ initial, maximum: max / 65536 });
  const w = new WebAssembly.Instance(module, { env: { memory }, ml2drender: { word_starts: () => 0 } }).exports as WebAssembly.Exports & {
    init_memory_limit(n: number): number;
    memory: WebAssembly.Memory;
    alloc(len: number): number;
    dealloc(ptr: number, len: number): void;
    renderer_new(...args: number[]): number;
    renderer_set_view(...args: number[]): number;
    renderer_render(id: number, oldest: number): number;
    renderer_free(id: number): void;
    encode_png(ptr: number, len: number, width: number, height: number): number;
    out_ptr(): number;
    out_len(): number;
    clear_out(): void;
  };

  assert.equal(w.memory, memory);
  assert.equal(w.init_memory_limit(max), 1);
  assert.equal(w.init_memory_limit(max * 2), 0);
  const output = () => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();
  const init = new TextEncoder().encode('{"version":8,"sources":{},"layers":[]}');
  const ptr = w.alloc(init.length);
  assert.ok(ptr);
  new Uint8Array(w.memory.buffer, ptr, init.length).set(init);
  const view = [0, 0, 0, 0, 32, 32, 1, 0, 0];
  const id = w.renderer_new(ptr, init.length, ...view);
  assert.ok(id);
  w.dealloc(ptr, init.length);

  function draw() {
    assert.equal(w.renderer_render(id, 0), 1);
    assert.equal(w.out_len(), 32 * 32 * 4);
    assert.equal(w.encode_png(w.out_ptr(), w.out_len(), 32, 32), 1);
    const png = output();
    assert.deepEqual([...png.subarray(0, 4)], [137, 80, 78, 71]);
    w.clear_out();
    return png;
  }

  const before = draw();
  assert.equal(w.alloc(max / 2 + 1), 0);
  assert.equal(w.alloc(0xffffffff), 0);
  assert.equal(w.renderer_set_view(id, 0, 0, 0, 0, 16384, 16384, 1, 0, 0), 0);
  assert.deepEqual(draw(), before);
  assert.equal(w.renderer_set_view(id, ...view), 1);

  // Keep multiple inputs live, release them out of order and verify that the
  // budget tracks all of them across memory growth.
  let seed = Number(process.env.FUZZ_SEED ?? 1);
  const random = () => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0);
  const live: [number, number, number][] = [];
  function release(index: number) {
    const [[p, n, value]] = live.splice(index, 1);
    const data = new Uint8Array(w.memory.buffer, p, n);
    assert.equal(data[0], value);
    assert.equal(data[n - 1], value);
    w.dealloc(p, n);
  }
  for (let step = 0; step < Number(process.env.FUZZ_STEPS ?? 1024); step++) {
    if (live.length && (live.length >= 16 || random() % 3 === 0)) {
      release(random() % live.length);
      continue;
    }
    const n = 1 + (random() % 16384);
    const p = w.alloc(n);
    assert.ok(p);
    const data = new Uint8Array(w.memory.buffer, p, n);
    assert.equal(data[0], 0);
    assert.equal(data[n - 1], 0);
    const value = random() & 255;
    data[0] = data[n - 1] = value;
    live.push([p, n, value]);
    assert.equal(w.alloc(max / 2), 0);
  }
  while (live.length) release(live.length - 1);
  assert.deepEqual(draw(), before);
  w.renderer_free(id);
  assert.equal(w.renderer_render(id, 0), 0);

  // Check the imported memory's maximum independently of the alloc() checks.
  const remaining = (max - w.memory.buffer.byteLength) / 65536;
  assert.ok(remaining >= 0);
  assert.throws(() => w.memory.grow(remaining + 1), RangeError);
  if (max === (16 << 20)) {
    // Growing up to the declared maximum must also succeed.
    w.memory.grow(remaining);
    assert.equal(w.memory.buffer.byteLength, max);
    assert.throws(() => w.memory.grow(1), RangeError);
  }
  console.log('ok: Wasm input ownership, frame recovery and memory limit', max / 1048576, 'MiB');
}

// The same compiled module can be instantiated with different limits.
check(16 << 20);
check(128 << 20);
