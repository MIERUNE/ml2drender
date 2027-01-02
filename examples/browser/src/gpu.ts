// Loaded only by a worker drawing a WebGPU pane. Keep the prototype Wasm
// and the executor together so the private frame format always matches.
import type { Crs } from '@ml2d/render';
import type { ContinuousRenderer, RolledView } from '../../../packages/ml2drender/internal/continuous.ts';
import { Executor } from '../../../packages/ml2drender/src/webgpu/executor.ts';
import url from '../../webgpu-prototype/public/ml2drender_wasm.wasm?url';

let module: Promise<WebAssembly.Module> | undefined;

export async function createGpu(invalidate: () => void) {
  const canvas = new OffscreenCanvas(1, 1);
  const gpu = await Executor.create(canvas);
  let lost: GPUDeviceLostInfo | undefined;
  void gpu.lost.then(info => {
    if (info.reason === 'destroyed') return;
    lost = info;
    invalidate();
  });
  try {
    module ??= WebAssembly.compileStreaming(fetch(url)).catch(error => {
      module = undefined;
      throw error;
    });
    return {
      wasm: await module,
      destroy: () => gpu.destroy(),
      async render(renderer: ContinuousRenderer, view: RolledView, signal: AbortSignal, crs?: Crs) {
        if (lost) throw new Error(`The GPU device was lost. ${lost.message}`.trim());
        const { bytes, loading } = await renderer.gpuFrame(view, signal, crs);
        signal.throwIfAborted();
        gpu.prepare({ bytes });
        gpu.present();
        return {
          bitmap: canvas.transferToImageBitmap(), loading, fading: gpu.pending,
          skipped: gpu.skipped.map(({ layer, reason }) => layer + ' (' + reason + ')'),
        };
      },
    };
  } catch (error) {
    gpu.destroy();
    throw error;
  }
}
