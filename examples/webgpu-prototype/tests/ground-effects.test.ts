import assert from 'node:assert/strict';
import { test } from 'node:test';
import { GroundEffects } from '../src/ground-effects.ts';

test('replacing a caster with a contact-only mesh clears the old shadow heights', t => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'GPUTextureUsage');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'GPUTextureUsage', original);
    else Reflect.deleteProperty(globalThis, 'GPUTextureUsage');
  });
  Object.assign(globalThis, { GPUTextureUsage: { RENDER_ATTACHMENT: 1, TEXTURE_BINDING: 2, COPY_DST: 4, COPY_SRC: 8 } });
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
});
