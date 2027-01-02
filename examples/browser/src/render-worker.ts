/// <reference lib="webworker" />
import { createCache, type Crs, type ProjectedRenderer, type InitOptions, MapRenderer, type SharedCache, type SourceTile, type Tile, type View } from '@ml2d/render';
import type { StyleSpecification } from 'maplibre-gl';
import { ContinuousRenderer, type RolledView } from '../../../packages/ml2drender/internal/continuous.ts';
import { frameBitmap, releaseSurface } from './bitmap.ts';
import { resourceLoader } from './resource-cache.ts';
import { traceResources } from './resource-timing.ts';

export type WorkerModule = { kind: 'module'; wasm: WebAssembly.Module; trace?: boolean; sharedGlyphs?: boolean };

/** How a pane obtains its glyphs. */
export interface GlyphOptions { local: boolean; overlap: boolean }

export type ContinuousView = RolledView & { pan?: { origin: View['center']; dx: number; dy: number } };

export type WorkerRequest =
  | { kind: 'init'; gpu?: boolean; continuous?: boolean; glyphs?: GlyphOptions; symbolFadeDuration?: number; generation: number; style: StyleSpecification; cache: NonNullable<InitOptions['cache']> }
  | { kind: 'cancel'; generation: number; id: number }
  | { kind: 'clear'; generation: number }
  /** A tile of the Web Mercator grid, or with `crs` of that CRS's grid. */
  | { kind: 'render'; generation: number; id: number; tile: Tile; crs?: Crs }
  | { kind: 'view'; generation: number; id: number; view: ContinuousView; crs?: Crs }
  | { kind: 'source'; generation: number; id: number; tile: SourceTile; crs: Crs };

export interface TileImage {
  bitmap: ImageBitmap;
  renderMs: number;
  loading?: boolean;
  fading?: boolean;
  skipped?: string[];
}

export type WorkerResponse =
  | { kind: 'invalidate'; generation: number }
  | { kind: 'ready'; generation: number }
  | ({ kind: 'image'; generation: number; id: number } & TileImage)
  | { kind: 'source'; generation: number; id: number; data: ArrayBuffer; renderMs: number }
  /** A background download failed. The renderer draws without it and requests it again later. */
  | { kind: 'download-error'; generation: number; message: string }
  /** `gpu` marks failures of the GPU renderer itself, which the CPU renderer may not have. */
  | { kind: 'error'; generation: number; id?: number; message: string; gpu: boolean };

let wasm: WebAssembly.Module | undefined;
let tracing = false;
let shareGlyphs = false;
let shared: SharedCache | undefined;
let generation = 0;
const jobs = new Map<number, AbortController>();
let renderer: MapRenderer | ContinuousRenderer | undefined;
let gpu: Awaited<ReturnType<typeof import('./gpu.ts').createGpu>> | undefined;
const worker = self as DedicatedWorkerGlobalScope;

const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);

// The demo assigns a new projection name every time the definition or grid changes.
let projected: ProjectedRenderer | undefined;
function projection(active: MapRenderer | ContinuousRenderer, crs: Crs) {
  if (!projected || !crs.name || projected.crs.name !== crs.name) projected = active.projected(crs);
  return projected;
}

worker.onmessage = async (event: MessageEvent<WorkerModule | WorkerRequest>) => {
  const request = event.data;
  if (request.kind === 'module') {
    wasm = request.wasm;
    tracing = !!request.trace;
    shareGlyphs = !!request.sharedGlyphs;
    return;
  }
  if (request.kind === 'clear' || request.kind === 'init') {
    for (const controller of jobs.values()) controller.abort();
    jobs.clear();
    releaseSurface();
    generation = request.generation;
    gpu?.destroy();
    gpu = undefined;
    renderer?.dispose();
    shared?.dispose();
    shared = undefined;
    renderer = undefined;
    projected = undefined;
    if (request.kind === 'clear') return;
    const shortLived = request.cache.ttlMs === 0;
    const loader = shortLived ? resourceLoader() : undefined;
    const loadResource = tracing ? traceResources(request.style, loader ?? resourceLoader(0)) : loader;
    // Each worker owns one scope per style generation. Persistent views retain glyphs themselves.
    if (shortLived && shareGlyphs && request.style.glyphs) {
      shared = createCache({ glyphBytes: 2 << 20, spriteBytes: 0, maxAgeMs: 5000 });
    }
    const cache = shared ? { ...request.cache, shared } : request.cache;
    const onInvalidate = request.continuous ? () => {
      if (request.generation === generation) worker.postMessage({ kind: 'invalidate', generation } satisfies WorkerResponse);
    } : undefined;
    // Otherwise one missing tile would reject the whole frame.
    const onError = request.continuous ? (error: unknown) => {
      if (request.generation === generation) worker.postMessage({ kind: 'download-error', generation, message: errorMessage(error) } satisfies WorkerResponse);
    } : undefined;
    let startingGpu = false;
    try {
      if (request.gpu && onInvalidate) {
        startingGpu = true;
        const device = await (await import('./gpu.ts')).createGpu(onInvalidate);
        if (request.generation !== generation) return device.destroy();
        gpu = device;
        startingGpu = false;
      }
      const options: InitOptions = {
        wasm: gpu?.wasm ?? wasm, overlapGlyphs: request.glyphs?.overlap ?? true,
        localIdeographFontFamily: request.glyphs?.local === false ? false : 'sans-serif',
        cache, loadResource,
      };
      const loaded = !request.continuous ? await MapRenderer.init(request.style, options)
        : await ContinuousRenderer.init(request.style, {
          ...options, onInvalidate, onError, symbolFadeDuration: request.symbolFadeDuration,
          // Like `createBrowserMap`. Large screens and dense 3D tiles can exceed the default.
          memoryLimit: 512 << 20,
        });
      if (request.generation !== generation) return loaded.dispose();
      renderer = loaded;
      worker.postMessage({ kind: 'ready', generation } satisfies WorkerResponse);
    } catch (error) {
      if (request.generation === generation) {
        gpu?.destroy();
        gpu = undefined;
        shared?.dispose();
        shared = undefined;
        worker.postMessage({ kind: 'error', generation, message: errorMessage(error), gpu: startingGpu } satisfies WorkerResponse);
      }
    }
    return;
  }
  const active = renderer;
  if (request.generation !== generation || !active) return;
  if (request.kind === 'cancel') {
    jobs.get(request.id)?.abort();
    return;
  }
  const controller = new AbortController();
  jobs.set(request.id, controller);
  const { signal } = controller;
  // The client bounds in-flight tiles. Resource waits may overlap, while each
  // synchronous Wasm call still runs to completion on this worker.
  const started = performance.now();
  try {
    if (request.kind === 'source') {
      const tile = await projection(active, request.crs).getTile(request.tile, { signal });
      if (request.generation !== generation) return;
      // The WASM backend returns a fresh copy. Keep the exact range for subarray outputs.
      const data = tile.byteOffset === 0 && tile.byteLength === tile.buffer.byteLength ? tile.buffer : tile.slice().buffer;
      worker.postMessage({ kind: 'source', generation, id: request.id, data, renderMs: performance.now() - started } satisfies WorkerResponse, [data]);
      return;
    }
    let result: TileImage;
    if (gpu) {
      if (request.kind !== 'view' || !(active instanceof ContinuousRenderer)) throw new Error('WebGPU requires a continuous view');
      const frame = await gpu.render(active, request.view, signal, request.crs);
      result = { ...frame, renderMs: performance.now() - started };
    } else {
      const target = request.crs ? projection(active, request.crs) : active;
      const image = request.kind === 'render' ? await target.renderTile(request.tile, { signal })
        : request.view.pan && !request.crs && active instanceof ContinuousRenderer ? await active.renderPixelPan(request.view, request.view.pan, signal)
        : await target.renderView(request.view, { signal });
      if (request.generation !== generation) return;
      signal.throwIfAborted();
      const renderMs = performance.now() - started;
      const bitmap = await frameBitmap(new ImageData(image.data, image.width, image.height));
      result = { bitmap, renderMs, loading: image.isLoading, fading: image.isFading };
    }
    const { bitmap } = result;
    if (request.generation !== generation || signal.aborted) {
      bitmap.close();
      signal.throwIfAborted();
      return;
    }
    try {
      worker.postMessage({ kind: 'image', generation, id: request.id, ...result } satisfies WorkerResponse, [bitmap]);
    } catch (error) {
      bitmap.close();
      throw error;
    }
  } catch (error) {
    if (request.generation === generation) {
      worker.postMessage({ kind: 'error', generation, id: request.id, message: errorMessage(error), gpu: !!gpu } satisfies WorkerResponse);
    }
  } finally {
    jobs.delete(request.id);
  }
};
