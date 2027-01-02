/** Draws the smaller levels of textures. */
export class Mips {
  readonly #device: GPUDevice;
  readonly #sampler: GPUSampler;
  readonly #pipeline: GPURenderPipeline;

  constructor(device: GPUDevice) {
    this.#device = device;
    this.#sampler = device.createSampler({ minFilter: 'linear', magFilter: 'linear' });
    const module = device.createShaderModule({ code: `
      @group(0) @binding(0) var larger: texture_2d<f32>;
      @group(0) @binding(1) var smooth_: sampler;
      struct Out { @builtin(position) position: vec4f, @location(0) uv: vec2f }
      @vertex fn vertex(@builtin(vertex_index) i: u32) -> Out {
        let p = vec2f(vec2u(i & 1u, i >> 1u)) * 2.0;
        return Out(vec4f(p.x * 2 - 1, 1 - p.y * 2, 0, 1), p);
      }
      @fragment fn fragment(in: Out) -> @location(0) vec4f { return textureSampleLevel(larger, smooth_, in.uv, 0.0); }` });
    this.#pipeline = device.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, targets: [{ format: 'rgba8unorm' }] } });
  }

  /** How many levels a texture has down to a single pixel. */
  static levels(width: number, height: number) { return 1 + Math.floor(Math.log2(Math.max(width, height))); }

  /** Average four pixels of each level for one of the next. */
  fill(encoder: GPUCommandEncoder, texture: GPUTexture) {
    for (let level = 1; level < texture.mipLevelCount; level++) {
      const view = (baseMipLevel: number) => texture.createView({ baseMipLevel, mipLevelCount: 1 });
      const pass = encoder.beginRenderPass({ colorAttachments: [{ view: view(level), loadOp: 'clear', clearValue: [0, 0, 0, 0], storeOp: 'store' }] });
      pass.setPipeline(this.#pipeline);
      pass.setBindGroup(0, this.#device.createBindGroup({ layout: this.#pipeline.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: view(level - 1) }, { binding: 1, resource: this.#sampler }] }));
      pass.draw(3);
      pass.end();
    }
  }
}
