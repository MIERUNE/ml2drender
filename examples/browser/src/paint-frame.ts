import { getFrameUpdate, type RenderedImage } from '@ml2drender/wasm';

/** Use as the draw callback of session.present on a dedicated 2D canvas. */
export function canvasPresenter(ctx: CanvasRenderingContext2D) {
  const { canvas } = ctx;
  let displayed: symbol | undefined;
  let cachedBuffer: ArrayBuffer | undefined;
  let cachedOffset = 0;
  let cachedLength = 0;
  let cachedImage: ImageData | undefined;
  let cachedWidth = 0;
  let cachedHeight = 0;
  function reset() { displayed = undefined; }
  canvas.addEventListener('contextrestored', reset);
  function draw(frame: RenderedImage) {
    const update = getFrameUpdate(frame);
    const { width, height } = frame;
    // A self-blit can cost more than a full upload. Only patch a stationary view.
    const patch = displayed !== undefined && update?.previous === displayed &&
      !update.dx && !update.dy && canvas.width === width && canvas.height === height;
    reset(); // A failed upload must also invalidate the previous contents.
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    const { buffer, byteOffset, byteLength } = frame.data;
    if (
      !cachedImage || cachedBuffer !== buffer || cachedOffset !== byteOffset || cachedLength !== byteLength ||
      cachedWidth !== width || cachedHeight !== height
    ) {
      cachedBuffer = buffer;
      cachedOffset = byteOffset;
      cachedLength = byteLength;
      cachedWidth = width;
      cachedHeight = height;
      cachedImage = new ImageData(frame.data, width, height);
    }
    const image = cachedImage;
    if (patch) {
      const { rects } = update;
      for (let i = 0; i < rects.length; i += 4) {
        const x = rects[i], y = rects[i + 1];
        ctx.putImageData(image, 0, 0, x, y, rects[i + 2] - x, rects[i + 3] - y);
      }
    } else {
      ctx.putImageData(image, 0, 0);
    }
    displayed = update?.token;
  }
  return {
    draw,
    reset,
    dispose: () => {
      canvas.removeEventListener('contextrestored', reset);
      cachedBuffer = undefined;
      cachedImage = undefined;
    },
  };
}
