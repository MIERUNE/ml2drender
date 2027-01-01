// What a session needs of a GPU. Kept apart from the executor, so that a map on the CPU never loads it.
/** What became of a frame: a picture, or why there is none. */
export type Painted = { bitmap: ImageBitmap; pending: boolean } | { refused: string };

/** Draws the frames of one core at a time. Each frame is a difference from the one before. */
export interface GpuPainter {
  /** Draw at once what `frame` returns. `core` names where it comes from. `restart` makes its next frame complete. */
  paint(core: object, width: number, height: number, restart: () => void, frame: () => Uint8Array<ArrayBuffer>): Painted;
  /** The Wasm module that prepares frames. */
  readonly module: WebAssembly.Module;
  dispose(): void;
}

/** Asks for a redraw when the device is lost or back. */
export type OpenPainter = (invalidate: () => void) => Promise<GpuPainter>;

/** Session option of this package only. A rejection becomes the reason for drawing on the CPU. */
export const openPainter = Symbol('WebGPU painter');
export type PainterOption = { [openPainter]?: OpenPainter };
