// One surface per render worker. transferToImageBitmap hands ownership of the
// finished image to the caller, so another job can reuse this context immediately.
let context: OffscreenCanvasRenderingContext2D | null | undefined;

export function releaseSurface() {
  context = undefined;
}

export function frameBitmap(image: ImageData): ImageBitmap | Promise<ImageBitmap> {
  if (context !== null && typeof OffscreenCanvas !== 'undefined') {
    try {
      if (context?.canvas.width !== image.width || context.canvas.height !== image.height) {
        context = new OffscreenCanvas(image.width, image.height).getContext('2d');
      }
      if (context && !context.isContextLost?.()) {
        context.putImageData(image, 0, 0);
        return context.canvas.transferToImageBitmap();
      }
    } catch {
      // Some engines expose a worker canvas without a usable 2D transfer path.
      context = null;
    }
  }
  return createImageBitmap(image);
}
