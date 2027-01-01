// Entry of the worker that createBrowserSession starts to draw with WebGPU. A file of its own, so
// that other maps do not load the executor, and no bundler has to split the code of a worker.
import { serveMapWorker } from './map-worker-start.ts';
import { createPainter } from './webgpu/painter.ts';

serveMapWorker(({ wasm }) => invalidate => createPainter(invalidate, wasm));
