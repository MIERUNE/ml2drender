interface Layer {
  mesh: number;
  offset: number;
  vertices: GPUBuffer;
  rows: number;
  contacts: number;
  transform: number[];
  shadow: number;
  sun: number[];
  ao: number[];
  /** What else the mask depends on: the scale of its picture and the tilt. */
  place: unknown;
}

interface Picture {
  texture: GPUTexture;
  view: GPUTextureView;
  bind: GPUBindGroup;
  // Both streams use the same buffer. A height edit normally writes only
  // the first part, leaving the contact bands reusable.
  previous: Map<number, { split: number; shadows?: string; contacts?: string }>;
  base?: { texture: GPUTexture; view: GPUTextureView; signature: string };
}

interface MaskDraw {
  layer: Layer;
  contact: boolean;
  signature: string;
}

// The red channel has the shadows and the green one the occlusion by walls. Projected roof and
// wall triangles overlap, so each keeps its maximum: regular alpha blending would multiply the same
// shadow many times. Shadows take away sunlight and occlusion ambient light, so the two add up.
export class GroundEffects {
  readonly #mask: GPURenderPipeline;
  readonly #caster: GPURenderPipeline;
  #heights?: { texture: GPUTexture; view: GPUTextureView };
  get heights() { return this.#heights?.view; }
  readonly #contact: GPURenderPipeline;
  readonly #composite: GPURenderPipeline;
  /** One for each picture of the ground. */
  #pictures: Picture[] = [];
  passes = 0;
  cachedPasses = 0;

  private readonly device: GPUDevice;

  constructor(device: GPUDevice, viewLayout: GPUBindGroupLayout) {
    this.device = device;
    const mask = device.createShaderModule({ code: `
      struct View { transform: vec4f, pixel: vec2f, size: vec2f, rotation: vec4f, shadow: f32, ao: f32, radius: f32, sun: vec2f, tilt: vec4f }
      @group(0) @binding(0) var<uniform> view: View;
      // The number near is 1 at a wall and 0 where its occlusion ends.
      struct Pixel { @builtin(position) pos: vec4f, @location(0) strength: vec2f, @location(1) near: f32 }
      fn project(p: vec2f, strength: vec2f, near: f32) -> Pixel {
        let r = view.rotation;
        var xy = p;
        if (any(r.xy != vec2f(0))) {
          xy = p.x * r.xy + p.y * vec2f(-r.y, r.x) + r.zw + view.size * 0.5;
        }
        // Without a draped ground, the shadows are tilted here: the sine and cosine, and the distance of the camera.
        let t = view.tilt;
        if (t.z > 0) {
          let d = xy - view.size * 0.5;
          return Pixel(vec4f(vec2f(d.x, -d.y * t.y) / view.size * 2, 0, 1 - d.y * t.x / t.z), strength, near);
        }
        return Pixel(vec4f(xy * view.transform.xy + view.transform.zw, 0, 1), strength, near);
      }
      // A corner, its height in meters and the opacity.
      @vertex fn vs(@location(0) p: vec4f) -> Pixel { return project(p.xy + p.z * view.sun, vec2f(p.w * view.shadow, 0), 1); }
      // The highest point on each light ray can cast onto a lower roof.
      @vertex fn caster(@location(0) p: vec4f) -> Pixel {
        return project(p.xy + p.z * view.sun, vec2f(select(0., p.z, p.w > 0.), 0), 1);
      }
      // A contact instance stores two endpoints, a unit perpendicular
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
        var near = 1.;
        if (i < 12u) {
          let k = i % 6u;
          if (k == 1u || k >= 4u) { p = edge.zw; }
          if (k >= 2u && k <= 4u) {
            p += view.radius * select(-band.xy, band.xy, i >= 6u);
            near = 0.;
          }
        } else if (i % 3u != 0u) {
          let sector = (i - 12u) / 3u;
          p += view.radius * cap[(sector + i % 3u - 1u) % 12u];
          near = 0.;
        }
        return project(p, vec2f(0, band.w * view.ao), near);
      }
      @fragment fn fs(p: Pixel) -> @location(0) vec2f {
        // As in AoKernel in crates/core/src/render/extrusion/occlusion.rs.
        let near = max(p.near, 0);
        return p.strength * near * sqrt(near);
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
    this.#caster = device.createRenderPipeline({ layout,
      vertex: { module: mask, entryPoint: 'caster', buffers: [
        { arrayStride: 16, attributes: [{ shaderLocation: 0, offset: 0, format: 'float32x4' }] },
      ] },
      fragment: { module: mask, targets: [{ format: 'r16float', blend: { color: max, alpha: max } }] },
    });
    this.#contact = device.createRenderPipeline({ layout, fragment,
      vertex: { module: mask, entryPoint: 'contact', buffers: [
        { arrayStride: 32, stepMode: 'instance', attributes: [
          { shaderLocation: 0, offset: 0, format: 'float32x4' },
          { shaderLocation: 1, offset: 16, format: 'float32x4' },
        ] },
      ] },
    });
    const composite = device.createShaderModule({ code: `
      @group(0) @binding(0) var darkness: texture_2d<f32>;
      @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
        return vec4f(select(-1., 3., i == 1u), select(-1., 3., i == 2u), 0., 1.);
      }
      @fragment fn fs(@builtin(position) p: vec4f) -> @location(0) vec4f {
        return vec4f(0., 0., 0., min(1., dot(textureLoad(darkness, vec2i(p.xy), 0).rg, vec2f(1))));
      }
    ` });
    const over: GPUBlendComponent = { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' };
    this.#composite = device.createRenderPipeline({
      layout: 'auto', vertex: { module: composite },
      depthStencil: { format: 'stencil8', stencilWriteMask: 0 },
      fragment: { module: composite, targets: [{ format: 'rgba8unorm', blend: { color: over, alpha: over } }] },
    });
  }

  release() {
    for (const picture of this.#pictures) {
      picture.texture.destroy();
      picture.base?.texture.destroy();
    }
    this.#pictures = [];
    this.#heights?.texture.destroy();
    this.#heights = undefined;
  }

  // Apply every upload, even if a later frame overtakes this one.
  invalidate(mesh: number, offset: number, length: number) {
    for (const { previous } of this.#pictures) {
      const saved = previous.get(mesh);
      if (!saved) continue;
      if (offset < saved.split) saved.shadows = undefined;
      if (offset + length > saved.split) saved.contacts = undefined;
    }
  }

  #paint(encoder: GPUCommandEncoder, view: GPUTextureView, views: GPUBindGroup,
         draws: MaskDraw[], label: string, loadOp: GPULoadOp) {
    const mask = encoder.beginRenderPass({ label, colorAttachments: [{ view,
      clearValue: [0, 0, 0, 0], loadOp, storeOp: 'store' }] });
    for (const { layer: { offset, vertices, rows, contacts }, contact } of draws) {
      const shadows = rows - contacts * 2;
      mask.setBindGroup(0, views, [offset]);
      if (contact) {
        mask.setPipeline(this.#contact);
        mask.setVertexBuffer(0, vertices, shadows * 16);
        mask.draw(48, contacts);
      } else {
        mask.setPipeline(this.#mask);
        mask.setVertexBuffer(0, vertices);
        mask.draw(shadows);
      }
    }
    mask.end();
    this.passes++;
  }

  renderMask(encoder: GPUCommandEncoder, width: number, height: number,
             views: GPUBindGroup, layers: Layer[], receivers: boolean, part = 0): GPUTextureView {
    const size = { width, height };
    let target = this.#pictures[part];
    if (target?.texture.width !== width || target.texture.height !== height) {
      target?.texture.destroy();
      target?.base?.texture.destroy();
      const texture = this.device.createTexture({ size, format: 'rg8unorm',
        usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST });
      const view = texture.createView();
      const bind = this.device.createBindGroup({ layout: this.#composite.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: view }] });
      target = this.#pictures[part] = { texture, view, bind, previous: new Map() };
    }
    const fixed: MaskDraw[] = [], changed: MaskDraw[] = [];
    const { previous } = target;
    target.previous = new Map();
    let removed = false, matched = 0;
    for (const layer of layers) {
      const { mesh, transform, rows, contacts, ao, sun, shadow, place } = layer;
      const split = (rows - contacts * 2) * 16;
      const old = previous.get(mesh);
      if (old) matched++;
      const shadows = split ? JSON.stringify(['shadow', mesh, transform, place, split, shadow, sun]) : '';
      const bands = contacts ? JSON.stringify(['contact', mesh, transform, place, split, contacts, ao]) : '';
      target.previous.set(mesh, { split, shadows, contacts: bands });
      if (shadows) (old?.shadows === shadows ? fixed : changed).push({ layer, contact: false, signature: shadows });
      if (bands) (old?.contacts === bands ? fixed : changed).push({ layer, contact: true, signature: bands });
      // Removing just one stream from a surviving mesh also changes the result.
      if (old && ((!shadows && old.shadows !== '') || (!bands && old.contacts !== ''))) removed = true;
    }
    // Unmatched meshes disappeared, even if new contact-only meshes replaced them.
    removed ||= matched < previous.size;
    // Ground AO does not occlude the sun. Keep the height field separate
    // and reuse it across contact-only changes and unchanged frames.
    if (!receivers || this.#heights?.texture.width !== width || this.#heights.texture.height !== height) {
      this.#heights?.texture.destroy();
      this.#heights = undefined;
    }
    if (receivers && (!this.#heights || removed || changed.some(d => !d.contact))) {
      if (!this.#heights) {
        const texture = this.device.createTexture({ size, format: 'r16float',
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
        this.#heights = { texture, view: texture.createView() };
      }
      const pass = encoder.beginRenderPass({ label: 'building shadow heights', colorAttachments: [
        { view: this.#heights.view, loadOp: 'clear', clearValue: [0, 0, 0, 0], storeOp: 'store' },
      ] });
      pass.setPipeline(this.#caster);
      for (const { offset, vertices, rows, contacts, shadow } of layers) {
        const count = rows - contacts * 2;
        if (!count || !shadow) continue;
        pass.setBindGroup(0, views, [offset]);
        pass.setVertexBuffer(0, vertices);
        pass.draw(count);
      }
      pass.end();
    }
    if (!changed.length && !removed) return target.view;

    // A maximum can be accumulated in any order. Restore the unchanged
    // contributions before drawing the changed ones, so old shadows can
    // shrink or disappear. Keep the maximum before bilinear draping.
    if (fixed.length && changed.length) {
      if (!target.base) {
        const texture = this.device.createTexture({ size, format: 'rg8unorm',
          usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC });
        target.base = { texture, view: texture.createView(), signature: '' };
      }
      const signature = JSON.stringify(fixed.map(d => d.signature));
      if (target.base.signature !== signature) {
        this.#paint(encoder, target.base.view, views, fixed, 'stable effects', 'clear');
        target.base.signature = signature;
      } else {
        this.cachedPasses++;
      }
      encoder.copyTextureToTexture({ texture: target.base.texture }, { texture: target.texture }, size);
      this.#paint(encoder, target.view, views, changed, 'changed effects', 'load');
    } else {
      target.base?.texture.destroy();
      target.base = undefined;
      this.#paint(encoder, target.view, views, changed.length ? changed : fixed, 'shadows and AO', 'clear');
    }
    return target.view;
  }

  /** Draw at the original position in the flat layer order, after preparing the mask. */
  composite(pass: GPURenderPassEncoder) {
    const { texture, bind } = this.#pictures[0]!;
    // The preceding tile may have clipped the pass to a small rectangle.
    pass.setScissorRect(0, 0, texture.width, texture.height);
    pass.setPipeline(this.#composite);
    pass.setBindGroup(0, bind);
    pass.draw(3);
  }
}
