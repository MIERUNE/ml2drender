import type { RenderedImage } from './api.ts';

/** Releases the GPU memory of pictures once a newer one shows, instead of when they are collected. */
export class FrameBitmaps {
  readonly #open = new Map<number, ImageBitmap>();
  add(sequence: number, bitmap: ImageBitmap) { this.#open.set(sequence, bitmap); }
  /** The frame on screen stays readable. */
  closeBefore(sequence: number) {
    for (const [id, bitmap] of this.#open) {
      if (id >= sequence) continue;
      bitmap.close();
      this.#open.delete(id);
    }
  }
}

/** Read a picture back from the GPU. */
export function readBitmap(bitmap: ImageBitmap): RenderedImage['data'] {
  const { width, height } = bitmap;
  // Closing a bitmap sets its size to zero.
  if (!width || !height) throw new Error('The pixels of this frame were released when a newer one was shown');
  const context = new OffscreenCanvas(width, height).getContext('2d', { willReadFrequently: true });
  if (!context) throw new Error('Could not acquire 2D canvas rendering context');
  context.drawImage(bitmap, 0, 0);
  return context.getImageData(0, 0, width, height).data as RenderedImage['data'];
}
