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

export function getUpdateToken(buffer: ArrayBuffer): symbol | undefined {
  return updates.get(buffer)?.token;
}

/** Raw update metadata decoded from Wasm linear memory while OUT is still alive. */
export interface RawFrameUpdate {
  readonly dx: number;
  readonly dy: number;
  /** -1 for a new base, >= 0 for the number of dirty rectangles. */
  readonly count: number;
  readonly rects: Uint32Array<ArrayBuffer>;
}

// Called synchronously with the Wasm output still alive. Never keep views of linear memory.
export function readUpdate(memory: ArrayBuffer, ptr: number): RawFrameUpdate {
  const [dx, dy, count, start] = new Int32Array(memory, ptr, 4);
  const rects = count > 0 ? new Uint32Array(memory, start >>> 0, count * 4).slice() : new Uint32Array(0);
  return { dx, dy, count, rects };
}

export function recordUpdate(buffer: ArrayBuffer, raw: RawFrameUpdate, previous?: symbol): symbol {
  const token = Symbol();
  updates.set(buffer, {
    token,
    previous: raw.count < 0 ? undefined : previous,
    dx: raw.dx,
    dy: raw.dy,
    rects: raw.rects,
  });
  return token;
}

export function clearUpdate(buffer: ArrayBuffer): void {
  updates.delete(buffer);
}

/** Copy only the dirty rectangles from `src` (Wasm linear memory view) into `dst` (same dimensions). */
export function patchPixelBuffer(
  dst: Uint8Array<ArrayBuffer>,
  src: Uint8Array,
  width: number,
  rects: Uint32Array,
): void {
  const stride = width * 4;
  for (let i = 0; i < rects.length; i += 4) {
    const x0 = rects[i]!, y0 = rects[i + 1]!, x1 = rects[i + 2]!, y1 = rects[i + 3]!;
    const rowBytes = (x1 - x0) * 4;
    if (rowBytes <= 0 || y1 <= y0) continue;
    let off = y0 * stride + x0 * 4;
    for (let y = y0; y < y1; y++) {
      dst.set(src.subarray(off, off + rowBytes), off);
      off += stride;
    }
  }
}
