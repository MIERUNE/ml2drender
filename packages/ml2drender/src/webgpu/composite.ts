/** The draws of a layer that is drawn apart and then put on the others as a whole. */
export interface Group { first: number; end: number; opacity: number; blend: string }

/** What fixed blending can do. The others read a copy of what is below. */
const FIXED: Record<string, GPUBlendFactor> = {
  normal: 'one-minus-src-alpha', 'plus-lighter': 'one', screen: 'one-minus-src',
};

/**
 * The same formulas as in crates/core/src/render/raster/blend.rs. s is the layer and d is what is below, premultiplied,
 * and cs and cb are the same colors without their alpha.
 */
const SHADER: Record<string, string> = {
  multiply: 'below * s + above * d + s * d',
  overlay: 'select(below * s + above * d + 2 * d * s, bright, 2 * d >= vec3f(da))',
  'hard-light': 'select(below * s + above * d + 2 * d * s, bright, 2 * s >= vec3f(sa))',
  difference: 's + d - 2 * min(s * da, d * sa)',
  exclusion: 's + d - 2 * s * d',
  darken: 's + d - max(s * da, d * sa)',
  lighten: 's + d - min(s * da, d * sa)',
  'soft-light': `mixed(select(cb - (1 - 2 * cs) * cb * (1 - cb),
    cb + (2 * cs - 1) * (select(sqrt(cb), ((16 * cb - 12) * cb + 4) * cb, cb <= vec3f(0.25)) - cb), cs >= vec3f(0.5)))`,
  'color-dodge': 'mixed(min(cb / max(1 - cs, vec3f(1e-3)), vec3f(1)))',
  'color-burn': 'mixed(1 - min((1 - cb) / max(cs, vec3f(1e-3)), vec3f(1)))',
  hue: 'mixed(withLum(withSat(cs, sat(cb)), lum(cb)))',
  saturation: 'mixed(withLum(withSat(cb, sat(cs)), lum(cb)))',
  color: 'mixed(withLum(cs, lum(cb)))',
  luminosity: 'mixed(withLum(cb, lum(cs)))',
};

const code = (blend: string) => `
@group(0) @binding(0) var layer: texture_2d<f32>;
@group(0) @binding(1) var<storage, read> opacities: array<f32>;
struct Out { @builtin(position) position: vec4f, @location(0) @interpolate(flat) opacity: f32 }
@vertex fn vertex(@builtin(vertex_index) i: u32, @builtin(instance_index) group: u32) -> Out {
  return Out(vec4f(f32(i % 2) * 4 - 1, f32(i / 2) * 4 - 1, 0, 1), opacities[group]);
}
fn source(in: Out) -> vec4f { return textureLoad(layer, vec2u(in.position.xy), 0) * in.opacity; }
${FIXED[blend] ? `
@fragment fn fragment(in: Out) -> @location(0) vec4f { return source(in); }` : `
@group(0) @binding(2) var backdrop: texture_2d<f32>;
fn lum(c: vec3f) -> f32 { return dot(c, vec3f(0.3, 0.59, 0.11)); }
fn low(c: vec3f) -> f32 { return min(min(c.x, c.y), c.z); }
fn high(c: vec3f) -> f32 { return max(max(c.x, c.y), c.z); }
fn sat(c: vec3f) -> f32 { return high(c) - low(c); }
fn withSat(c: vec3f, s: f32) -> vec3f { return select(vec3f(), (c - low(c)) * s / max(sat(c), 1e-9), sat(c) > 0); }
fn withLum(old: vec3f, goal: f32) -> vec3f {
  var c = old + goal - lum(old);
  let l = lum(c);
  let n = low(c);
  let x = high(c);
  if (n < 0) { c = l + (c - l) * l / (l - n); }
  if (x > 1) { c = l + (c - l) * (1 - l) / (x - l); }
  return c;
}
@fragment fn fragment(in: Out) -> @location(0) vec4f {
  let over = source(in);
  if (over.a == 0) { discard; }
  let under = textureLoad(backdrop, vec2u(in.position.xy), 0);
  let s = over.rgb; let sa = over.a; let d = under.rgb; let da = under.a;
  let below = 1 - da; let above = 1 - sa;
  ${SHADER[blend]!.includes('bright') ? 'let bright = s + d + da * s + sa * d - sa * da - 2 * d * s;' : ''}
  ${SHADER[blend]!.includes('mixed') ? 'let cs = s / sa; let cb = select(vec3f(), d / max(da, 1e-9), da > 0);' : ''}
  return vec4f(${SHADER[blend]!.replace(/^mixed/, 'below * s + above * d + sa * da * ')}, sa + da * above);
}`}`;

/** Textures as large as the canvas, only while a layer needs them. */
export class Composites {
  readonly #device: GPUDevice;
  readonly #format: GPUTextureFormat;
  readonly #pipelines = new Map<string, GPURenderPipeline>();
  readonly #textures = new Map<string, GPUTexture>();
  readonly #views = new Map<string, GPUTextureView>();
  readonly #binds = new Map<string, GPUBindGroup>();
  #opacities?: GPUBuffer;
  #opacityData = new Float32Array(8);

  constructor(device: GPUDevice, format: GPUTextureFormat) {
    this.#device = device;
    this.#format = format;
  }

  /** Call once before the passes of a frame. */
  prepare(groups: Group[], width: number, height: number) {
    const reads = groups.some(g => !FIXED[g.blend]);
    for (const [name, usage, needed] of [
      ['layer', GPUTextureUsage.RENDER_ATTACHMENT, groups.length > 0], ['backdrop', GPUTextureUsage.COPY_DST, reads],
    ] as const) {
      const old = this.#textures.get(name);
      if (!needed && !old) continue;
      if (needed && old?.width === width && old.height === height) continue;
      old?.destroy();
      this.#textures.delete(name);
      this.#views.delete(name);
      this.#binds.clear();
      if (needed) {
        const texture = this.#device.createTexture({ size: [width, height], format: this.#format, usage: usage | GPUTextureUsage.TEXTURE_BINDING });
        this.#textures.set(name, texture);
        this.#views.set(name, texture.createView());
      }
    }
    if (!groups.length) return;
    if (!this.#opacities || this.#opacities.size < groups.length * 4) {
      this.#opacities?.destroy();
      this.#opacities = this.#device.createBuffer({ size: groups.length * 8, usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST });
      this.#binds.clear();
    }
    if (this.#opacityData.length < groups.length) {
      this.#opacityData = new Float32Array(Math.max(groups.length, this.#opacityData.length * 2));
    }
    for (let i = 0; i < groups.length; i++) this.#opacityData[i] = groups[i]!.opacity;
    this.#device.queue.writeBuffer(this.#opacities, 0, this.#opacityData, 0, groups.length);
  }

  /** The pass that the layer is drawn in. */
  begin(encoder: GPUCommandEncoder, stencil: GPUTextureView) {
    return encoder.beginRenderPass({
      colorAttachments: [{ view: this.#views.get('layer')!, clearValue: [0, 0, 0, 0], loadOp: 'clear', storeOp: 'store' }],
      depthStencilAttachment: { view: stencil, stencilLoadOp: 'clear', stencilStoreOp: 'discard' },
    });
  }

  /** Put group `i` on the target, whose last pass has ended. */
  finish(encoder: GPUCommandEncoder, target: GPUTexture, { blend }: Group, i: number) {
    const fixed = FIXED[blend];
    const backdrop = this.#textures.get('backdrop');
    if (!fixed) encoder.copyTextureToTexture({ texture: target }, { texture: backdrop! }, [target.width, target.height]);
    let pipeline = this.#pipelines.get(blend);
    if (!pipeline) {
      const module = this.#device.createShaderModule({ code: code(blend) });
      const factors: GPUBlendComponent = { srcFactor: 'one', dstFactor: fixed! };
      pipeline = this.#device.createRenderPipeline({
        layout: 'auto', vertex: { module },
        fragment: { module, targets: [{ format: this.#format, ...(fixed && { blend: { color: factors, alpha: factors } }) }] },
      });
      this.#pipelines.set(blend, pipeline);
    }
    let bind = this.#binds.get(blend);
    if (!bind) {
      bind = this.#device.createBindGroup({ layout: pipeline.getBindGroupLayout(0), entries: [
        { binding: 0, resource: this.#views.get('layer')! }, { binding: 1, resource: { buffer: this.#opacities! } },
        ...(fixed ? [] : [{ binding: 2, resource: this.#views.get('backdrop')! }])] });
      this.#binds.set(blend, bind);
    }
    const pass = encoder.beginRenderPass({ colorAttachments: [{ view: target.createView({ mipLevelCount: 1 }), loadOp: 'load', storeOp: 'store' }] });
    pass.setPipeline(pipeline);
    pass.setBindGroup(0, bind);
    pass.draw(3, 1, 0, i);
    pass.end();
  }
}
