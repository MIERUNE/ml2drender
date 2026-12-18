/// <reference lib="webworker" />
import { type Crs, type InitOptions, MapRenderer, type SourceTile, type Tile } from '@ml2drender/wasm';
import type { StyleSpecification } from 'maplibre-gl';
import { resourceLoader } from './resource-cache.ts';

export type WorkerModule = { kind: 'module'; wasm: WebAssembly.Module };

export type WorkerRequest =
  | { kind: 'init'; generation: number; style: StyleSpecification; cache: NonNullable<InitOptions['cache']> }
  /** A tile of the Web Mercator grid, or with `crs` of that CRS's grid. */
  | { kind: 'render'; generation: number; id: number; tile: Tile; crs?: Crs }
  | { kind: 'source'; generation: number; id: number; tile: SourceTile; crs: Crs };

export type WorkerResponse =
  | { kind: 'ready'; generation: number }
  | { kind: 'image'; generation: number; id: number; bitmap: ImageBitmap; renderMs: number }
  | { kind: 'source'; generation: number; id: number; data: ArrayBuffer; renderMs: number }
  | { kind: 'error'; generation: number; id?: number; message: string };

let wasm: WebAssembly.Module | undefined;
let generation = 0;
let renderer: MapRenderer | undefined;
const worker = self as DedicatedWorkerGlobalScope;

worker.onmessage = async (event: MessageEvent<WorkerModule | WorkerRequest>) => {
  const request = event.data;
  if (request.kind === 'module') {
    wasm = request.wasm;
    return;
  }
  if (request.kind === 'init') {
    generation = request.generation;
    renderer = undefined;
    const loadResource = request.cache.ttlMs === 0 ? resourceLoader() : undefined;
    void MapRenderer.init(request.style, { wasm, cache: request.cache, loadResource })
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
      const tile = await active.projected(request.crs).getTile(request.tile);
      if (request.generation !== generation) return;
      const data = tile.slice().buffer;
      worker.postMessage({ kind: 'source', generation, id: request.id, data, renderMs: performance.now() - started } satisfies WorkerResponse, [data]);
      return;
    }
    const target = request.crs ? active.projected(request.crs) : active;
    const image = await target.renderTile(request.tile);
    if (request.generation !== generation) return;
    const renderMs = performance.now() - started;
    const bitmap = await createImageBitmap(new ImageData(image.data, image.width, image.height));
    if (request.generation !== generation) {
      bitmap.close();
      return;
    }
    try {
      worker.postMessage({ kind: 'image', generation, id: request.id, bitmap, renderMs } satisfies WorkerResponse, [bitmap]);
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
