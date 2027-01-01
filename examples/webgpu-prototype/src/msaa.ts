// A draped scene resolves directly to the canvas. A run of buildings above
// already drawn 2D layers must preserve their color beneath partial coverage.
export class SceneMSAA {
  readonly #device: GPUDevice;
  #color?: { texture: GPUTexture; view: GPUTextureView; bind?: GPUBindGroup };
  #pipeline?: GPURenderPipeline;

  constructor(device: GPUDevice) {
    this.#device = device;
  }

  release() {
    this.#color?.texture.destroy();
    this.#color = undefined;
  }

  view(width: number, height: number, transient: boolean) {
    const usage = GPUTextureUsage.RENDER_ATTACHMENT |
      (transient ? GPUTextureUsage.TRANSIENT_ATTACHMENT ?? 0 : GPUTextureUsage.TEXTURE_BINDING);
    const texture = this.#color?.texture;
    if (texture?.width !== width || texture.height !== height || texture.usage !== usage) {
      this.release();
      const color = this.#device.createTexture({ size: [width, height], format: 'rgba8unorm', sampleCount: 4, usage });
      this.#color = { texture: color, view: color.createView() };
    }
    return this.#color!.view;
  }

  composite(encoder: GPUCommandEncoder, target: GPUTextureView) {
    if (!this.#pipeline) {
      const module = this.#device.createShaderModule({ code: `
        @group(0) @binding(0) var samples: texture_multisampled_2d<f32>;
        @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
          return vec4f(select(-1., 3., i == 1u), select(-1., 3., i == 2u), 0., 1.);
        }
        @fragment fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
          let at = vec2i(p.xy);
          return (textureLoad(samples, at, 0) + textureLoad(samples, at, 1)
                + textureLoad(samples, at, 2) + textureLoad(samples, at, 3)) * 0.25;
        }` });
      const over: GPUBlendComponent = { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' };
      this.#pipeline = this.#device.createRenderPipeline({
        layout: 'auto', vertex: { module },
        fragment: { module, targets: [{ format: 'rgba8unorm', blend: { color: over, alpha: over } }] },
      });
    }
    const color = this.#color!;
    color.bind ??= this.#device.createBindGroup({ layout: this.#pipeline.getBindGroupLayout(0),
      entries: [{ binding: 0, resource: color.view }] });
    const pass = encoder.beginRenderPass({ colorAttachments: [{ view: target, loadOp: 'load', storeOp: 'store' }] });
    pass.setPipeline(this.#pipeline);
    pass.setBindGroup(0, color.bind);
    pass.draw(3);
    pass.end();
  }
}
