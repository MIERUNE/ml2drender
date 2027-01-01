/** The picture of the ground that a tilted camera shows, if it is larger than the view: its size, what it has more on
 * each side, and the part that shows, in device pixels. */
export interface GroundMap { size: [number, number]; margin: [number, number]; shown: [number, number, number, number] }

/** A part of that picture in a texture as large as the view. */
export interface Region { x: number; y: number; scale: number }

/** The most textures. The shader of the terrain has as many. */
export const MOST = 3;
const LEVELS = 5;

/** The whole view in full size, then larger parts of the ground in smaller sizes, each around the last. */
export function regions(map: GroundMap | null, width: number, height: number): Region[] {
  if (!map) return [{ x: 0, y: 0, scale: 1 }];
  const [left, top, right, bottom] = map.shown;
  const [x, y] = map.margin;
  // Close to the camera, the ground goes on a little below the view from above.
  const near = { x, y: y + Math.round(Math.max(0, Math.min(bottom - y - height, height / 5))), scale: 1 };
  if (left >= near.x && top >= near.y && right <= near.x + width && bottom <= near.y + height) return [near];
  const least = Math.min(1, width / (right - left), height / (bottom - top));
  const whole = { x: (left + right - width / least) / 2, y: bottom - height / least, scale: least };
  if (least > 0.7) return [near, whole];
  const scale = Math.sqrt(least);
  const middle = { x: x + (width - width / scale) / 2, y: near.y + height * 1.05 - height / scale, scale };
  return [near, middle, whole];
}

/** Textures of the ground, with smaller copies for ground that is seen at a low angle. */
export class GroundMaps {
  readonly #device: GPUDevice;
  readonly #pipeline: GPURenderPipeline;
  readonly #sampler: GPUSampler;
  readonly textures: GPUTexture[];
  readonly views: GPUTextureView[];
  bind!: GPUBindGroup;
  readonly #layout: GPUBindGroupLayout;
  readonly width: number;
  readonly height: number;
  #darkness: GPUTextureView[] = [];
  /** What they show, and the meshes of that. */
  draws?: readonly unknown[];
  meshes = new Set<number>();

  constructor(device: GPUDevice, layout: GPUBindGroupLayout, count: number, width: number, height: number) {
    this.width = width;
    this.height = height;
    this.#device = device;
    this.#layout = layout;
    const mipLevelCount = Math.min(LEVELS, 1 + Math.floor(Math.log2(Math.max(width, height))));
    this.textures = Array.from({ length: count }, () => device.createTexture({ size: [width, height], format: 'rgba8unorm', mipLevelCount,
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_SRC }));
    this.views = this.textures.map(texture => texture.createView({ mipLevelCount: 1 }));
    this.#sampler = device.createSampler({ minFilter: 'linear', magFilter: 'linear', mipmapFilter: 'linear', maxAnisotropy: 8 });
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

  /** Use these masks of the shadows, one for each picture. They change without repainting the pictures. */
  darken(masks: GPUTextureView[]) {
    if (masks.length === this.#darkness.length && masks.every((mask, i) => mask === this.#darkness[i])) return;
    this.#darkness = masks;
    this.bind = this.#device.createBindGroup({ layout: this.#layout, entries: [
      ...Array.from({ length: MOST }, (_, i) => ({ binding: i, resource: (this.textures[i] ?? this.textures[0]!).createView() })),
      { binding: MOST, resource: this.#sampler },
      ...Array.from({ length: MOST }, (_, i) => ({ binding: MOST + 1 + i, resource: masks[i] ?? masks[0]! })),
    ] });
  }

  /** Draw the smaller copies after a change. */
  shrink(encoder: GPUCommandEncoder) {
    for (const texture of this.textures) for (let level = 1; level < texture.mipLevelCount; level++) {
      const view = (baseMipLevel: number) => texture.createView({ baseMipLevel, mipLevelCount: 1 });
      const pass = encoder.beginRenderPass({ colorAttachments: [{ view: view(level), loadOp: 'clear', clearValue: [0, 0, 0, 0], storeOp: 'store' }] });
      pass.setPipeline(this.#pipeline);
      pass.setBindGroup(0, this.#device.createBindGroup({ layout: this.#pipeline.getBindGroupLayout(0),
        entries: [{ binding: 0, resource: view(level - 1) }, { binding: 1, resource: this.#sampler }] }));
      pass.draw(3);
      pass.end();
    }
  }

  destroy() { for (const texture of this.textures) texture.destroy(); }
}
