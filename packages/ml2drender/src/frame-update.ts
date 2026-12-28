import type { RenderedImage } from './api.ts';

/** Optional incremental presentation data for an unmodified image. @experimental */
export interface FrameUpdate {
  /** Identity of this result. Keep this token instead of holding the pixels. */
  readonly token: symbol;
  /** Apply the update only when this token matches the displayed frame. Otherwise draw the full image. */
  readonly previous?: symbol;
  /** Shift the old pixels horizontally by this many physical pixels before replacing rectangles. */
  readonly dx: number;
  /** Shift the old pixels vertically by this many physical pixels before replacing rectangles. */
  readonly dy: number;
  /** Disjoint physical pixel bounds in the new image, packed as x0, y0, x1, y1 with exclusive ends. */
  readonly rects: Uint32Array<ArrayBuffer>;
}

const updates = new WeakMap<ArrayBuffer, FrameUpdate>();

/**
 * Presentation hint for an unmodified image. Use the complete image if the hint or its previous token
 * is absent, a frame was skipped, or the display surface changed. The image always owns all its pixels.
 * Currently provided for retained Wasm frames only.
 * @experimental
 */
export function getFrameUpdate(image: RenderedImage): FrameUpdate | undefined {
  return updates.get(image.data.buffer);
}

// Called synchronously with the Wasm output still alive. Never keep views of linear memory.
export function recordUpdate(buffer: ArrayBuffer, memory: ArrayBuffer, ptr: number, previous?: symbol): symbol {
  const [dx, dy, count, start] = new Int32Array(memory, ptr, 4);
  const rects = count > 0 ? new Uint32Array(memory, start >>> 0, count * 4).slice() : new Uint32Array(0);
  const token = Symbol();
  updates.set(buffer, { token, previous: count < 0 ? undefined : previous, dx, dy, rects });
  return token;
}
