import assert from 'node:assert/strict';
import test from 'node:test';
import { frameBitmap, releaseSurface } from '../src/bitmap.ts';

test('worker reuses the surface until resize, handles loss and falls back on transfer errors', async () => {
  let creations = 0, lost = false, broken = false;
  const fallback = {} as ImageBitmap;
  const frame = (width: number) => ({ width, height: 200 }) as ImageData;
  class Canvas {
    image?: ImageData;
    constructor(width: number, height: number) { Object.assign(this, { width, height }); creations++; }
    getContext() {
      return {
        canvas: this, isContextLost: () => lost,
        putImageData: (image: ImageData) => { this.image = image; },
      };
    }
    transferToImageBitmap() {
      if (broken) throw Error('unavailable');
      return this.image;
    }
  }
  Object.assign(globalThis, { OffscreenCanvas: Canvas, createImageBitmap: async () => fallback });
  for (const image of [frame(400), frame(400), frame(401)]) assert.equal(await frameBitmap(image), image);
  assert.equal(creations, 2);
  lost = true;
  assert.equal(await frameBitmap(frame(401)), fallback);
  lost = false;
  broken = true;
  assert.equal(await frameBitmap(frame(401)), fallback);
  broken = false;
  assert.equal(await frameBitmap(frame(401)), fallback);
  releaseSurface();
  const next = frame(401);
  assert.equal(await frameBitmap(next), next);
  assert.equal(creations, 3);
});
