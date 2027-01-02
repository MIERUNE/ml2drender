import type { Mips } from './mips.ts';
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
  readonly #mips: Mips;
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

  constructor(device: GPUDevice, mips: Mips, layout: GPUBindGroupLayout, count: number, width: number, height: number) {
    this.width = width;
    this.height = height;
    this.#device = device;
    this.#layout = layout;
    const mipLevelCount = Math.min(LEVELS, 1 + Math.floor(Math.log2(Math.max(width, height))));
    this.textures = Array.from({ length: count }, () => device.createTexture({ size: [width, height], format: 'rgba8unorm', mipLevelCount,
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_SRC }));
    this.views = this.textures.map(texture => texture.createView({ mipLevelCount: 1 }));
    this.#sampler = device.createSampler({ minFilter: 'linear', magFilter: 'linear', mipmapFilter: 'linear', maxAnisotropy: 8 });
    this.#mips = mips;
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
  shrink(encoder: GPUCommandEncoder) { for (const texture of this.textures) this.#mips.fill(encoder, texture); }

  destroy() { for (const texture of this.textures) texture.destroy(); }
}
