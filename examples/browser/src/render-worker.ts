/// <reference lib="webworker" />
import { type Crs, type ProjectedRenderer, type InitOptions, MapRenderer, type SourceTile, type Tile, type View } from '@ml2drender/wasm';
import type { StyleSpecification } from 'maplibre-gl';
import { resourceLoader } from './resource-cache.ts';

export type WorkerModule = { kind: 'module'; wasm: WebAssembly.Module };

export type WorkerRequest =
  | { kind: 'init'; continuous?: boolean; symbolFadeDuration?: number; generation: number; style: StyleSpecification; cache: NonNullable<InitOptions['cache']> }
  | { kind: 'clear'; generation: number }
  /** A tile of the Web Mercator grid, or with `crs` of that CRS's grid. */
  | { kind: 'render'; generation: number; id: number; tile: Tile; crs?: Crs }
  | { kind: 'view'; generation: number; id: number; view: View; crs?: Crs }
  | { kind: 'source'; generation: number; id: number; tile: SourceTile; crs: Crs };

export type WorkerResponse =
  | { kind: 'invalidate'; generation: number }
  | { kind: 'ready'; generation: number }
  | { kind: 'image'; generation: number; id: number; bitmap: ImageBitmap; renderMs: number; loading?: boolean; fading?: boolean }
  | { kind: 'source'; generation: number; id: number; data: ArrayBuffer; renderMs: number }
  | { kind: 'error'; generation: number; id?: number; message: string };

let wasm: WebAssembly.Module | undefined;
let generation = 0;
let renderer: MapRenderer | undefined;
const worker = self as DedicatedWorkerGlobalScope;

// The demo assigns a new projection name every time the definition or grid changes.
let projected: ProjectedRenderer | undefined;
function projection(active: MapRenderer, crs: Crs) {
  if (!projected || !crs.name || projected.crs.name !== crs.name) projected = active.projected(crs);
  return projected;
}

worker.onmessage = async (event: MessageEvent<WorkerModule | WorkerRequest>) => {
  const request = event.data;
  if (request.kind === 'module') {
    wasm = request.wasm;
    return;
  }
  if (request.kind === 'clear') {
    generation = request.generation;
    renderer?.dispose();
    renderer = undefined;
    projected = undefined;
    return;
  }
  if (request.kind === 'init') {
    generation = request.generation;
    renderer?.dispose();
    renderer = undefined;
    projected = undefined;
    const loadResource = request.cache.ttlMs === 0 ? resourceLoader() : undefined;
    const onInvalidate = request.continuous ? () => {
      if (request.generation === generation) worker.postMessage({ kind: 'invalidate', generation } satisfies WorkerResponse);
    } : undefined;
    void MapRenderer.init(request.style, { wasm, onInvalidate, cache: request.cache, symbolFadeDuration: request.symbolFadeDuration, loadResource })
      .then((loaded) => {
        if (request.generation !== generation) return;
        renderer = loaded;
        worker.postMessage({ kind: 'ready', generation } satisfies WorkerResponse);
      })
      .catch((error: unknown) => {
        if (request.generation === generation) {
          worker.postMessage({ kind: 'error', generation, message: String(error) } satisfies WorkerResponse);
        }
      });
    return;
  }
  const active = renderer;
  if (request.generation !== generation || !active) return;
  // The client bounds in-flight tiles. Resource waits may overlap, while each
  // synchronous Wasm call still runs to completion on this worker.
  const started = performance.now();
  try {
    if (request.kind === 'source') {
      const tile = await projection(active, request.crs).getTile(request.tile);
      if (request.generation !== generation) return;
      // The WASM backend returns a fresh copy. Keep the exact range for subarray outputs.
      const data = tile.byteOffset === 0 && tile.byteLength === tile.buffer.byteLength ? tile.buffer : tile.slice().buffer;
      worker.postMessage({ kind: 'source', generation, id: request.id, data, renderMs: performance.now() - started } satisfies WorkerResponse, [data]);
      return;
    }
    const target = request.crs ? projection(active, request.crs) : active;
    const image = request.kind === 'view' ? await target.renderView(request.view) : await target.renderTile(request.tile);
    if (request.generation !== generation) return;
    const renderMs = performance.now() - started;
    const bitmap = await createImageBitmap(new ImageData(image.data, image.width, image.height));
    if (request.generation !== generation) {
      bitmap.close();
      return;
    }
    try {
      worker.postMessage({ kind: 'image', generation, id: request.id, bitmap, renderMs, loading: image.isLoading, fading: image.isFading } satisfies WorkerResponse, [bitmap]);
    } catch (error) {
      bitmap.close();
      throw error;
    }
  } catch (error) {
    if (request.generation === generation) {
      worker.postMessage({ kind: 'error', generation, id: request.id, message: String(error) } satisfies WorkerResponse);
    }
  }
};
