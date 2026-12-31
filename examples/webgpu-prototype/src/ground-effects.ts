// Shadows and ground AO share a single mask. Projected roof and wall triangles
// overlap, so regular alpha blending would multiply the same shadow many times.
export class GroundEffects {
  readonly #mask: GPURenderPipeline;
  readonly #composite: GPURenderPipeline;
  #target?: { texture: GPUTexture; view: GPUTextureView; bind: GPUBindGroup };

  constructor(private readonly device: GPUDevice, viewLayout: GPUBindGroupLayout) {
    const mask = device.createShaderModule({ code: `
      struct View { transform: vec4f, pixel: vec2f, size: vec2f, rotation: vec4f }
      @group(0) @binding(0) var<uniform> view: View;
      struct Pixel { @builtin(position) pos: vec4f, @location(0) strength: f32 }
      @vertex fn vs(@location(0) p: vec3f) -> Pixel {
        let r = view.rotation;
        var xy = p.xy;
        if (any(r.xy != vec2f(0))) {
          xy = p.x * r.xy + p.y * vec2f(-r.y, r.x) + r.zw + view.size * 0.5;
        }
        return Pixel(vec4f(xy * view.transform.xy + view.transform.zw, 0, 1), p.z);
      }
      @fragment fn fs(p: Pixel) -> @location(0) f32 { return p.strength; }
    ` });
    const max: GPUBlendComponent = { operation: 'max', srcFactor: 'one', dstFactor: 'one' };
    this.#mask = device.createRenderPipeline({
      layout: device.createPipelineLayout({ bindGroupLayouts: [viewLayout] }),
      vertex: { module: mask, buffers: [{ arrayStride: 16, attributes: [{ shaderLocation: 0, offset: 0, format: 'float32x3' }] }] },
      fragment: { module: mask, targets: [{ format: 'r8unorm', blend: { color: max, alpha: max } }] },
    });
    const composite = device.createShaderModule({ code: `
      @group(0) @binding(0) var darkness: texture_2d<f32>;
      @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
        return vec4f(select(-1., 3., i == 1u), select(-1., 3., i == 2u), 0., 1.);
      }
      @fragment fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
        return vec4f(0., 0., 0., textureLoad(darkness, vec2i(p.xy), 0).r);
      }
    ` });
    const over: GPUBlendComponent = { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' };
    this.#composite = device.createRenderPipeline({
      layout: 'auto', vertex: { module: composite },
      fragment: { module: composite, targets: [{ format: 'rgba8unorm', blend: { color: over, alpha: over } }] },
    });
  }

  release() {
    this.#target?.texture.destroy();
    this.#target = undefined;
  }

  draw(encoder: GPUCommandEncoder, target: GPUTextureView, width: number, height: number,
       views: GPUBindGroup, offset: number, vertices: GPUBuffer, count: number) {
    if (this.#target?.texture.width !== width || this.#target.texture.height !== height) {
      this.release();
      const texture = this.device.createTexture({ size: [width, height], format: 'r8unorm',
        usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
      const view = texture.createView();
      const bind = this.device.createBindGroup({ layout: this.#composite.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: view }] });
      this.#target = { texture, view, bind };
    }
    const mask = encoder.beginRenderPass({ colorAttachments: [{ view: this.#target.view,
      clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }] });
    mask.setPipeline(this.#mask);
    mask.setBindGroup(0, views, [offset]);
    mask.setVertexBuffer(0, vertices);
    mask.draw(count);
    mask.end();
    const overlay = encoder.beginRenderPass({ colorAttachments: [{ view: target, loadOp: 'load', storeOp: 'store' }] });
    overlay.setPipeline(this.#composite);
    overlay.setBindGroup(0, this.#target.bind);
    overlay.draw(3);
    overlay.end();
  }
}
