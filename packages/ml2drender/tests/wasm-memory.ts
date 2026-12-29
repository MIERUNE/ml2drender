import assert from 'node:assert/strict';
import test from 'node:test';
import { brokenInstances, check, type MemoryExports, numericOutput, withBytes, withOutput, withText } from '../src/wasm-memory.ts';

function instance() {
  const memory = new WebAssembly.Memory({ initial: 1 });
  const freed: number[][] = [];
  let cleared = 0;
  let next = 32;
  const w: MemoryExports = {
    memory,
    alloc(len) { next += len; return next - len; },
    dealloc(ptr, len) { freed.push([ptr, len]); },
    out_ptr: () => 8,
    out_len: () => 3,
    clear_out() { cleared++; },
    xy_ptr: () => 16,
  };
  return { w, freed, clears: () => cleared };
}

test('UTF-8 and empty inputs release exactly their allocations on a host error', () => {
  const { w, freed } = instance();
  const error = new Error('host failure');
  assert.throws(() => withText(w, '地', (ptr, len) => {
    assert.deepEqual(new Uint8Array(w.memory.buffer, ptr, len), new TextEncoder().encode('地'));
    withBytes(w, new Uint8Array(), (p, n) => assert.deepEqual([p, n], [0, 0]));
    withBytes(w, new Uint8Array(2), () => { throw error; });
  }), e => e === error);
  assert.deepEqual(freed, [[35, 2], [32, 3]]);
  assert.ok(!brokenInstances.has(w));
});

test('memory growth detaching the input during allocation still frees the original length', () => {
  const { w, freed } = instance();
  const input = new Uint8Array(w.memory.buffer, 8, 4);
  w.alloc = () => { w.memory.grow(1); return 32; };
  assert.throws(() => withBytes(w, input, () => assert.fail('copy should fail')), TypeError);
  assert.deepEqual(freed, [[32, 4]]);
  assert.ok(!brokenInstances.has(w));
});

test('a nested trap prevents all outer cleanup, even with an empty input', () => {
  for (const size of [0, 1]) {
    const { w, freed, clears } = instance();
    const trap = new WebAssembly.RuntimeError('unreachable');
    assert.throws(() => withBytes(w, new Uint8Array(2), () =>
      withOutput(w, () => withBytes(w, new Uint8Array(size), () => { throw trap; }))), e => e === trap);
    assert.ok(brokenInstances.has(w));
    assert.deepEqual(freed, []);
    assert.equal(clears(), 0);
  }
});

test('an allocator trap marks the instance even without an outer caller', () => {
  const { w, freed } = instance();
  w.alloc = () => { throw new WebAssembly.RuntimeError('allocation failed'); };
  assert.throws(() => withText(w, 'x', () => {}), WebAssembly.RuntimeError);
  assert.ok(brokenInstances.has(w));
  assert.deepEqual(freed, []);
});

test('output is consumed once, including decode errors, and numeric reads use current memory', () => {
  const { w, clears } = instance();
  new Uint8Array(w.memory.buffer, 8, 3).set(new TextEncoder().encode('bad'));
  assert.throws(() => check(w, 0), /bad/);
  assert.throws(() => withOutput(w, () => { throw new Error('decode'); }), /decode/);
  assert.equal(clears(), 2);
  w.memory.grow(1);
  new Float64Array(w.memory.buffer, 16, 2).set([1.5, -2]);
  assert.deepEqual([...numericOutput(w, 2)], [1.5, -2]);
});
