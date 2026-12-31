// Shadows and ground AO share a single mask. Projected roof and wall triangles
// overlap, so regular alpha blending would multiply the same shadow many times.
// The frame carries the same per-channel shares as the CPU shadow field.
// Keep the two maxima independent. Shadows remove sunlight and AO removes sky light.
export const GROUND_LIGHT = `
  struct GroundLight { direct: vec3f, ambient: vec3f }
  fn groundLoss(light: GroundLight, mask: vec2f) -> vec3f {
    return light.direct * mask.x + light.ambient * mask.y;
  }
`;

export class GroundEffects {
  readonly #mask: GPURenderPipeline;
  readonly #contact: GPURenderPipeline;
  readonly #composite: GPURenderPipeline;
  #target?: { texture: GPUTexture; view: GPUTextureView; bind: GPUBindGroup };

  constructor(private readonly device: GPUDevice, viewLayout: GPUBindGroupLayout) {
    const mask = device.createShaderModule({ code: `
      struct View { transform: vec4f, pixel: vec2f, size: vec2f, rotation: vec4f, shadow: f32, ao: f32, radius: f32, meters: f32, sun: vec2f }
      @group(0) @binding(0) var<uniform> view: View;
      struct Pixel { @builtin(position) pos: vec4f, @location(0) strength: vec3f }
      fn project(point: vec2f, strength: vec3f) -> Pixel {
        let r = view.rotation;
        var xy = point;
        if (any(r.xy != vec2f(0))) {
          xy = point.x * r.xy + point.y * vec2f(-r.y, r.x) + r.zw + view.size * 0.5;
        }
        return Pixel(vec4f(xy * view.transform.xy + view.transform.zw, 0, 1), strength);
      }
      // A corner, its height in meters and the opacity.
      @vertex fn vs(@location(0) p: vec4f) -> Pixel { return project(p.xy + p.z * view.sun, vec3f(p.w * view.shadow, 0, 0)); }
      // A contact instance stores two endpoints, base and wall height in meters
      // and the feature opacity. Expand the two strips and a cap at the first
      // endpoint. Every vertex of the closed ring starts exactly one edge.
      const C = 0.8660254037844386;
      const cap = array<vec2f, 12>(
        vec2f(1,0), vec2f(C,0.5), vec2f(0.5,C), vec2f(0,1),
        vec2f(-0.5,C), vec2f(-C,0.5), vec2f(-1,0), vec2f(-C,-0.5),
        vec2f(-0.5,-C), vec2f(0,-1), vec2f(0.5,-C), vec2f(C,-0.5));
      @vertex fn contact(@builtin(vertex_index) i: u32, @location(0) edge: vec4f,
                         @location(1) band: vec4f) -> Pixel {
        var p = edge.xy;
        let lift = clamp(1. - band.x / view.meters, 0., 1.);
        let wall = min(1., band.y / view.meters);
        let strength = view.ao * band.w * lift * sqrt(lift) * wall;
        var falloff = 1.;
        if (i < 12u) {
          let k = i % 6u;
          if (k == 1u || k >= 4u) { p = edge.zw; }
          if (k >= 2u && k <= 4u) {
            let edgeDir = normalize(edge.zw - edge.xy);
            let normal = vec2f(-edgeDir.y, edgeDir.x);
            p += view.radius * select(-normal, normal, i >= 6u);
            falloff = 0.;
          }
        } else if (i % 3u != 0u) {
          let sector = (i - 12u) / 3u;
          p += view.radius * cap[(sector + i % 3u - 1u) % 12u];
          falloff = 0.;
        }
        return project(p, vec3f(0, strength, falloff));
      }
      @fragment fn fs(p: Pixel) -> @location(0) vec2f {
        let f = clamp(p.strength.z, 0., 1.);
        return vec2f(p.strength.x, p.strength.y * f * sqrt(f));
      }
    ` });
    const max: GPUBlendComponent = { operation: 'max', srcFactor: 'one', dstFactor: 'one' };
    const layout = device.createPipelineLayout({ bindGroupLayouts: [viewLayout] });
    const fragment: GPUFragmentState = { module: mask,
      targets: [{ format: 'rg8unorm', blend: { color: max, alpha: max } }] };
    this.#mask = device.createRenderPipeline({ layout, fragment,
      vertex: { module: mask, entryPoint: 'vs', buffers: [
        { arrayStride: 16, attributes: [{ shaderLocation: 0, offset: 0, format: 'float32x4' }] },
      ] },
    });
    this.#contact = device.createRenderPipeline({ layout, fragment,
      vertex: { module: mask, entryPoint: 'contact', buffers: [
        { arrayStride: 32, stepMode: 'instance', attributes: [
          { shaderLocation: 0, offset: 0, format: 'float32x4' },
          { shaderLocation: 1, offset: 16, format: 'float32x4' },
        ] },
      ] },
    });
    const composite = device.createShaderModule({ code: GROUND_LIGHT + `
      struct Settings { reserved: array<vec4f, 7>, light: GroundLight }
      @group(0) @binding(0) var<uniform> settings: Settings;
      @group(1) @binding(0) var darkness: texture_2d<f32>;
      @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
        return vec4f(select(-1., 3., i == 1u), select(-1., 3., i == 2u), 0., 1.);
      }
      @fragment fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
        return vec4f(groundLoss(settings.light, textureLoad(darkness, vec2i(p.xy), 0).rg), 0.);
      }
    ` });
    const darken: GPUBlendComponent = { srcFactor: 'zero', dstFactor: 'one-minus-src' };
    const textureLayout = device.createBindGroupLayout({
      entries: [{ binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: {} }],
    });
    this.#composite = device.createRenderPipeline({
      layout: device.createPipelineLayout({ bindGroupLayouts: [viewLayout, textureLayout] }), vertex: { module: composite },
      fragment: { module: composite, targets: [{ format: 'rgba8unorm', blend: { color: darken, alpha: { srcFactor: 'zero', dstFactor: 'one' } } }] },
    });
  }

  release() {
    this.#target?.texture.destroy();
    this.#target = undefined;
  }

  renderMask(encoder: GPUCommandEncoder, width: number, height: number,
       views: GPUBindGroup, layers: { offset: number; vertices: GPUBuffer; rows: number; contacts: number }[]): GPUTextureView {
    if (this.#target?.texture.width !== width || this.#target.texture.height !== height) {
      this.release();
      const texture = this.device.createTexture({ size: [width, height], format: 'rg8unorm',
        usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
      const view = texture.createView();
      const bind = this.device.createBindGroup({ layout: this.#composite.getBindGroupLayout(1),
        entries: [{ binding: 0, resource: view }] });
      this.#target = { texture, view, bind };
    }
    const mask = encoder.beginRenderPass({ colorAttachments: [{ view: this.#target.view,
      clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }] });
    for (const { offset, vertices, rows, contacts } of layers) {
      const shadows = rows - contacts * 2;
      mask.setBindGroup(0, views, [offset]);
      if (shadows) {
        mask.setPipeline(this.#mask);
        mask.setVertexBuffer(0, vertices);
        mask.draw(shadows);
      }
      if (contacts) {
        mask.setPipeline(this.#contact);
        mask.setVertexBuffer(0, vertices, shadows * 16);
        mask.draw(48, contacts);
      }
    }
    mask.end();
    return this.#target.view;
  }

  draw(encoder: GPUCommandEncoder, target: GPUTextureView, width: number, height: number,
       views: GPUBindGroup, layers: { offset: number; vertices: GPUBuffer; rows: number; contacts: number }[]) {
    this.renderMask(encoder, width, height, views, layers);
    const overlay = encoder.beginRenderPass({ colorAttachments: [{ view: target, loadOp: 'load', storeOp: 'store' }] });
    overlay.setPipeline(this.#composite);
    overlay.setBindGroup(0, views, [layers[0]!.offset]);
    overlay.setBindGroup(1, this.#target!.bind);
    overlay.draw(3);
    overlay.end();
  }
}
