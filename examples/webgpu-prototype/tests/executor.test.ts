import assert from 'node:assert/strict';
import { test } from 'node:test';
import { sameInputs } from '../../../packages/ml2drender/src/webgpu/frame-inputs.ts';
import { PassState } from '../../../packages/ml2drender/src/webgpu/pass-state.ts';
import { parseParts } from '../../../packages/ml2drender/src/webgpu/frame.ts';

test('borrowed GPU writes use their part of Wasm memory even in reverse upload order', () => {
  const memory = new ArrayBuffer(128);
  const words = new DataView(memory);
  // Header, then three separate pieces in a different order in memory.
  [64, 8, 120, 8, 80, 4, 96, 12].forEach((n, i) => words.setUint32(4 + 4 * i, n, true));
  words.setUint32(64, 4, true);
  new Uint8Array(memory, 68, 4).set(new TextEncoder().encode('{}  '));
  const [header, payload] = parseParts(new Uint8Array(memory, 4, 32));
  assert.deepEqual(header, {});
  assert.equal(payload.byteLength, 24);
  for (const [start, end, offset] of [[16, 24, 100], [8, 12, 80], [0, 8, 120]] as const) {
    const bytes = payload.subarray(start, end);
    assert.equal(bytes.buffer, memory);
    assert.equal(bytes.byteOffset, offset);
    assert.equal(bytes.length, end - start);
  }
  assert.throws(() => payload.subarray(4, 12), /crosses/);
  assert.throws(() => payload.subarray(22, 26), RangeError);
  assert.throws(() => parseParts(new Uint8Array(memory, 4, 31)), /Invalid/);
});

test('cache inputs compare nested frame values and preserve draw order', () => {
  const frame = [
    [{ mesh: 1, pieces: [[0, 4]], owner: null }, { mesh: 2, pieces: [[1, 2]] }],
    [[1, [[1, 2], [3, 4]]]], [{ x: 2, y: 3, scale: 1 }],
  ] as const;
  assert.ok(sameInputs(frame, structuredClone(frame)));
  assert.ok(!sameInputs(frame, [[...frame[0]].reverse(), frame[1], frame[2]]));
  assert.ok(!sameInputs(frame, [frame[0], [[1, [[1, 2], [3, 4.01]]]], frame[2]]));
  assert.ok(!sameInputs(frame, [frame[0], frame[1], [{ x: 2, y: 3, scale: 0.5 }]]));
  assert.ok(!sameInputs({ owner: null }, {}));
  assert.ok(!sameInputs({}, { owner: null }));
  assert.ok(!sameInputs([], {}));
});

test('unchanged bindings and scissor are skipped only within their pass', () => {
  const calls: string[] = [];
  const pass = () => new PassState({
    setPipeline() { calls.push('pipeline'); },
    setVertexBuffer() { calls.push('vertex'); },
    setBindGroup(slot: number) { calls.push('bind' + slot); },
    setStencilReference(mark: number) { calls.push('mark' + mark); },
    setScissorRect() { calls.push('clip'); },
  } as unknown as GPURenderPassEncoder);
  const pipeline = {} as GPURenderPipeline, vertices = {} as GPUBuffer, bind = {} as GPUBindGroup;
  const apply = (state: PassState) => {
    state.pipeline(pipeline);
    state.vertex(vertices);
    state.bind(1, bind);
    state.stencil(1);
    state.scissor(0, 0, 64, 64);
  };
  const first = pass();
  apply(first);
  apply(first);
  first.afterComposite();
  apply(first);
  first.bind(2, bind);
  first.bind(1, {} as GPUBindGroup);
  first.stencil(0);
  first.scissor(1, 0, 64, 64);
  apply(pass());
  const initial = ['pipeline', 'vertex', 'bind1', 'mark1', 'clip'];
  assert.deepEqual(calls, [...initial, 'pipeline', 'clip', 'bind2', 'bind1', 'mark0', 'clip', ...initial]);
});
