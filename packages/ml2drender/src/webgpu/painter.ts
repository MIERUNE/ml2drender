import type { GpuPainter, Painted } from '../gpu-painter.ts';
import { compileWasm } from '../wasm-bridge.ts';
import { Executor } from './executor.ts';

const MODULE_URL = () => new URL('../../wasm/ml2drender_webgpu.wasm', import.meta.url).href;
/** Waits before asking for a new device. A machine that keeps losing it stays on the CPU. */
const RETRY_MS = [0, 5000, 30_000];
/** A device that has worked for so long starts the waits over. A map can stay open for days. */
const STEADY_MS = 60_000;

const message = (error: unknown) => error instanceof Error ? error.message : String(error);

/** Draw on an offscreen canvas with WebGPU. Rejects where the browser has none. */
export async function createPainter(invalidate: () => void, module?: WebAssembly.Module): Promise<GpuPainter> {
  if (module && !WebAssembly.Module.exports(module).some(({ name }) => name === 'renderer_gpu_reset')) {
    throw new Error('WebGPU needs the Wasm module @ml2drender/wasm/webgpu.wasm');
  }
  const canvas = new OffscreenCanvas(1, 1);
  let executor: Executor | undefined;
  let owner: object | undefined;
  let reason = '';
  let losses = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;

  async function open() {
    let failed = false;
    const opened = performance.now();
    const next: Executor = await Executor.create(canvas, error => {
      // The picture may be incomplete, and the same frame would fail again.
      console.error(error.message);
      if (failed || executor !== next) return;
      failed = true;
      stop(next, `WebGPU reported an error: ${error.message}`);
      // Except that memory can become free, such as what this device held for earlier views. Give it time.
      if (error instanceof GPUOutOfMemoryError) retry(opened, 1);
    });
    if (disposed) return next.destroy();
    if (!next.reaches(canvas)) {
      next.destroy();
      throw new Error('This browser gives empty pictures of a WebGPU canvas');
    }
    executor = next;
    void next.lost.then(({ message: text }) => {
      if (executor !== next) return;
      stop(next, `The GPU device was lost. ${text}`.trim());
      retry(opened);
    });
  }

  function stop(from: Executor, why: string) {
    executor = owner = undefined;
    reason = why;
    from.destroy();
    if (!disposed) invalidate();
  }

  /** Ask for another device, after at least the wait number `from`. `opened` is when the last one came, if it did. */
  function retry(opened = Infinity, from = 0) {
    if (performance.now() - opened >= STEADY_MS) losses = 0;
    losses = Math.max(losses, from);
    const wait = RETRY_MS[losses++];
    if (disposed || wait === undefined) return;
    timer = setTimeout(() => {
      open().then(() => { if (!disposed) invalidate(); }, error => {
        reason = message(error);
        retry();
      });
    }, wait);
  }

  const compiled = module ?? compileWasm(MODULE_URL());
  const [loaded] = await Promise.all([compiled, open()]).catch(error => {
    disposed = true;
    executor?.destroy();
    throw error;
  });

  return {
    module: loaded,
    paint(core, width, height, restart, frame): Painted {
      const gpu = executor;
      if (!gpu) return { refused: reason };
      if (Math.max(width, height) > gpu.maxSize) {
        return { refused: `The GPU draws at most ${gpu.maxSize} pixels in each direction` };
      }
      let bytes: Uint8Array<ArrayBuffer>;
      try {
        if (owner !== core) {
          // Two cores give different things the same number.
          owner = undefined;
          gpu.reset();
          restart();
        }
        // A failed frame leaves the core as it was, and the executor with it.
        bytes = frame();
        owner = core;
      } catch (error) {
        if (error instanceof WebAssembly.RuntimeError) throw error;
        return { refused: message(error) };
      }
      try {
        gpu.prepare({ bytes });
        gpu.present();
        const { skipped, pending } = gpu;
        if (skipped.length) {
          return { refused: skipped.map(({ layer, reason }) => `${layer}: ${reason}`).join('; ') };
        }
        return { bitmap: canvas.transferToImageBitmap(), pending };
      } catch (error) {
        // Part of the frame may be there. Start over with a complete one.
        owner = undefined;
        return { refused: message(error) };
      }
    },
    dispose() {
      disposed = true;
      clearTimeout(timer);
      executor?.destroy();
      executor = undefined;
    },
  };
}
