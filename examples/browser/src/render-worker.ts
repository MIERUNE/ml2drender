/// <reference lib="webworker" />
import type { ResourceResult } from './resources.ts';
import { type ProjectedRenderer, type InitOptions, type Crs, MapRenderer, type SourceTile, type Tile } from '@ml2drender/wasm';
import type { StyleSpecification } from 'maplibre-gl';

export type WorkerModule = { kind: 'module'; wasm: WebAssembly.Module };

export type WorkerRequest =
  | { kind: 'init'; generation: number; style: StyleSpecification; cache: NonNullable<InitOptions['cache']>; shareResources: boolean }
  /** A tile of the Web Mercator grid, or with `crs` of that CRS's grid. */
  | { kind: 'render'; generation: number; id: number; tile: Tile; crs?: Crs }
  | { kind: 'source'; generation: number; id: number; tile: SourceTile; crs: Crs };

export type WorkerResponse =
  | { kind: 'resource'; generation: number; url: string; port: MessagePort }
  | { kind: 'ready'; generation: number }
  | { kind: 'image'; generation: number; id: number; bitmap: ImageBitmap; renderMs: number }
  | { kind: 'source'; generation: number; id: number; data: ArrayBuffer; renderMs: number }
  | { kind: 'error'; generation: number; id?: number; message: string };

let wasm: WebAssembly.Module | undefined;
let generation = 0;
let renderer: MapRenderer | undefined;
const worker = self as DedicatedWorkerGlobalScope;

function sharedResource(generation: number, url: string): Promise<Uint8Array<ArrayBuffer> | null> {
  return new Promise((resolve, reject) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = ({ data }: MessageEvent<ResourceResult>) => {
      port1.close();
      if ('error' in data) reject(new Error(data.error));
      else resolve(data.bytes);
    };
    worker.postMessage({ kind: 'resource', generation, url: new URL(url, self.location.href).href, port: port2 } satisfies WorkerResponse, [port2]);
  });
}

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
  if (request.kind === 'init') {
    generation = request.generation;
    renderer = undefined;
    projected = undefined;
    void MapRenderer.init(request.style, {
      wasm,
      cache: request.cache,
      loadResource: request.shareResources ? url => sharedResource(request.generation, url) : undefined,
    })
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
