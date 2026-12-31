// A draped scene resolves directly to the canvas. A run of buildings above
// already drawn 2D layers must preserve their color beneath partial coverage.
export class SceneMSAA {
  readonly color: GPUTexture;
  readonly view: GPUTextureView;
  #overlay?: { pipeline: GPURenderPipeline; bind: GPUBindGroup };

  constructor(private readonly device: GPUDevice, width: number, height: number) {
    this.color = device.createTexture({ size: [width, height], format: 'rgba8unorm', sampleCount: 4,
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
    this.view = this.color.createView();
  }

  composite(encoder: GPUCommandEncoder, target: GPUTextureView) {
    if (!this.#overlay) {
      const module = this.device.createShaderModule({ code: `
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
      const pipeline = this.device.createRenderPipeline({
        layout: 'auto', vertex: { module },
        fragment: { module, targets: [{ format: 'rgba8unorm', blend: { color: over, alpha: over } }] },
      });
      const bind = this.device.createBindGroup({ layout: pipeline.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: this.view }] });
      this.#overlay = { pipeline, bind };
    }
    const pass = encoder.beginRenderPass({ colorAttachments: [{ view: target, loadOp: 'load', storeOp: 'store' }] });
    pass.setPipeline(this.#overlay.pipeline);
    pass.setBindGroup(0, this.#overlay.bind);
    pass.draw(3);
    pass.end();
  }
}
