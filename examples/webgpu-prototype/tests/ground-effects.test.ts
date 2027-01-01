import assert from 'node:assert/strict';
import { test, type TestContext } from 'node:test';
import { SceneMSAA } from '../../../packages/ml2drender/src/webgpu/msaa.ts';
import { GroundEffects } from '../../../packages/ml2drender/src/webgpu/ground-effects.ts';

function mockTextureUsage(t: TestContext) {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'GPUTextureUsage');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'GPUTextureUsage', original);
    else Reflect.deleteProperty(globalThis, 'GPUTextureUsage');
  });
  Object.assign(globalThis, { GPUTextureUsage: { RENDER_ATTACHMENT: 1, TEXTURE_BINDING: 2, COPY_DST: 4, COPY_SRC: 8 } });
}

test('replacing a caster with a contact-only mesh clears the old shadow heights', t => {
  mockTextureUsage(t);
  const device = {
    createShaderModule() {}, createPipelineLayout() {}, createBindGroup() {},
    createRenderPipeline: () => ({ getBindGroupLayout() {} }),
    createTexture: ({ size }: { size: object }) => ({ ...size, createView: () => ({}), destroy() {} }),
  } as unknown as GPUDevice;
  const heights: number[][] = [];
  const encoder = {
    copyTextureToTexture() {},
    beginRenderPass({ label }: GPURenderPassDescriptor) {
      const draws: number[] = [];
      if (label === 'building shadow heights') heights.push(draws);
      return {
        setBindGroup() {}, setPipeline() {}, setVertexBuffer() {}, end() {},
        draw(count: number) { draws.push(count); },
      };
    },
  } as unknown as GPUCommandEncoder;
  const effects = new GroundEffects(device, {} as GPUBindGroupLayout);
  const first = { mesh: 1, rows: 3, contacts: 0, offset: 0, vertices: {} as GPUBuffer,
    transform: [], shadow: 1, sun: [], ao: [], place: null };
  const render = (other: typeof first, width = 32) =>
    effects.renderMask(encoder, width, 32, {} as GPUBindGroup, [first, other], true);
  render({ ...first, mesh: 2, rows: 6 });
  const contact = { ...first, mesh: 3, rows: 2, contacts: 1 };
  render(contact);
  effects.invalidate(3, 0, 32);
  render(contact);
  assert.deepEqual(heights, [[3, 6], [3]]);
  const view = effects.heights;
  render(contact, 64);
  assert.notEqual(effects.heights, view);
  assert.deepEqual(heights, [[3, 6], [3], [3]]);

  // Composite into the caller's pass, independent of the preceding tile's scissor.
  const calls: number[][] = [];
  effects.composite({
    setScissorRect(...rect: number[]) { calls.push(rect); },
    setPipeline() {}, setBindGroup() {},
    draw(count: number) { calls.push([count]); },
  } as unknown as GPURenderPassEncoder);
  assert.deepEqual(calls, [[0, 0, 64, 32], [3]]);
});

test('MSAA keeps the overlay pipeline across resizes and only discards resolve-only color', t => {
  mockTextureUsage(t);
  const usages: number[] = [];
  let pipelines = 0, bindings = 0, destroyed = 0;
  const device = {
    createTexture({ size, usage }: { size: number[]; usage: number }) {
      usages.push(usage);
      return { width: size[0], height: size[1], usage, createView: () => ({}), destroy() { destroyed++; } };
    },
    createShaderModule() {},
    createRenderPipeline() { pipelines++; return { getBindGroupLayout() {} }; },
    createBindGroup() { bindings++; return {}; },
  } as unknown as GPUDevice;
  const encoder = {
    beginRenderPass: () => ({ setPipeline() {}, setBindGroup() {}, draw() {}, end() {} }),
  } as unknown as GPUCommandEncoder;
  const aa = new SceneMSAA(device);
  // Missing TRANSIENT_ATTACHMENT falls back to a render attachment without sampling.
  aa.view(64, 32, true);
  Object.assign(GPUTextureUsage, { TRANSIENT_ATTACHMENT: 16 });
  aa.view(64, 32, true);
  assert.equal(pipelines, 0);
  for (const width of [64, 64, 128]) {
    aa.view(width, 32, false);
    aa.composite(encoder, {} as GPUTextureView);
  }
  aa.release();
  assert.deepEqual(usages, [1, 17, 3, 3]);
  assert.equal(pipelines, 1);
  assert.equal(bindings, 2);
  assert.equal(destroyed, 4);
});
