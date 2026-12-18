import { assetPool } from './shared-assets.ts';
import type { Crs, SourceTile, Tile } from '@ml2drender/wasm';
import type { StyleSpecification } from 'maplibre-gl';
import type { WorkerModule, WorkerRequest, WorkerResponse } from './render-worker';

type TileImage = Pick<Extract<WorkerResponse, { kind: 'image' }>, 'bitmap' | 'renderMs'>;
type SourceData = Pick<Extract<WorkerResponse, { kind: 'source' }>, 'data' | 'renderMs'>;

// Each worker's WASM memory stays at its peak (hundreds of MB for a dense style in a projected CRS). Touch devices,
// whose browsers kill a page sooner, get one worker. Keep compiled styles but release fetched resources and
// decoded tiles between renders. Desktop workers already retain their renderer.
const TOUCH = matchMedia('(pointer: coarse)').matches;
const MAX_WORKERS = TOUCH ? 1 : 4;
const CACHE = TOUCH ? { ttlMs: 0, reuseStyle: true } : { ttlMs: Infinity };
// Leave a core for the main thread and MapLibre's own workers.
const WORKER_COUNT = Math.min(MAX_WORKERS, Math.max(1, (navigator.hardwareConcurrency || 2) - 1));

interface Job {
  request: Exclude<WorkerRequest, { kind: 'init' }>;
  signal: AbortSignal;
  resolve: (tile: TileImage | SourceData) => void;
  reject: (error: unknown) => void;
}

interface Slot {
  worker: Worker;
  active: Map<number, Job>;
  waiting: Set<Job>;
  draining: boolean;
  initializing?: { resolve: () => void; reject: (error: Error) => void };
}

/** Owns a pool of render workers so the map only deals with images and style changes. */
export class TileWorker {
  /** Worker messages arrive in order, so the module is available before the first style. */
  setModule(wasm: WebAssembly.Module) {
    for (const slot of this.slots) {
      slot.worker.postMessage({ kind: 'module', wasm } satisfies WorkerModule);
    }
  }

  private readonly slots: Slot[] = Array.from({ length: WORKER_COUNT }, () => ({
    active: new Map(),
    waiting: new Set(),
    draining: false,
    worker: new Worker(new URL('./render-worker.ts', import.meta.url), { type: 'module' }),
  }));
  private assets = assetPool();
  private generation = 0;
  private nextId = 0;

  constructor() {
    for (const slot of this.slots) {
      slot.worker.onmessage = (event: MessageEvent<WorkerResponse>) => {
        const response = event.data;
        if (response.kind === 'asset') {
          if (response.generation === this.generation) {
            void this.assets(response.url, response.reply);
          } else {
            response.reply.postMessage({ error: 'Style changed' });
            response.reply.close();
          }
          return;
        }
        if (response.generation !== this.generation) {
          if (response.kind === 'image') response.bitmap.close();
          return;
        }
        if (response.kind === 'ready') {
          slot.initializing?.resolve();
          slot.initializing = undefined;
        } else if (response.kind === 'error' && response.id === undefined) {
          slot.initializing?.reject(new Error(response.message));
          slot.initializing = undefined;
        } else {
          const job = response.id === undefined ? undefined : slot.active.get(response.id);
          if (!job) {
            if (response.kind === 'image') response.bitmap.close();
            return;
          }
          slot.active.delete(job.request.id);
          if (job.signal.aborted) {
            if (response.kind === 'image') response.bitmap.close();
          } else if (response.kind === 'error') {
            job.reject(new Error(response.message));
          } else {
            job.resolve(response);
          }
          this.dispatch(slot);
        }
      };
      slot.worker.onerror = (event) => {
        const error = new Error(event.message);
        this.rejectAll(slot, error);
      };
    }
  }

  private rejectAll(slot: Slot, error: Error) {
    slot.initializing?.reject(error);
    slot.initializing = undefined;
    for (const job of slot.waiting) job.reject(error);
    slot.waiting.clear();
    for (const job of slot.active.values()) job.reject(error);
    slot.active.clear();
  }

  async init(style: StyleSpecification): Promise<void> {
    const replaced = new Error('Style changed');

    const generation = ++this.generation;
    this.assets = assetPool();
    await Promise.all(this.slots.map((slot) => {
      this.rejectAll(slot, replaced);
      return new Promise<void>((resolve, reject) => {
        slot.initializing = { resolve, reject };
        slot.worker.postMessage({ kind: 'init', generation, style, shareAssets: this.slots.length > 1, cache: CACHE } satisfies WorkerRequest);
      });
    }));
  }

  /** A tile of the Web Mercator grid, or with `crs` of that CRS's grid. */
  render(tile: Tile, crs: Crs | undefined, signal: AbortSignal): Promise<TileImage> {
    return this.request({ kind: 'render', tile, crs }, signal) as Promise<TileImage>;
  }

  /** A tile of a source of the style in `crs` (see `ProjectedRenderer.getTile`). */
  getTile(tile: SourceTile, crs: Crs, signal: AbortSignal): Promise<SourceData> {
    return this.request({ kind: 'source', tile, crs }, signal) as Promise<SourceData>;
  }

  private async request(body: { kind: 'render'; tile: Tile; crs?: Crs } | { kind: 'source'; tile: SourceTile; crs: Crs }, signal: AbortSignal) {
    signal.throwIfAborted();
    const { promise, resolve, reject } = Promise.withResolvers<TileImage | SourceData>();
    const job = { request: { ...body, generation: this.generation, id: ++this.nextId }, signal, resolve, reject };
    const load = (slot: Slot) => slot.waiting.size + slot.active.size;
    // Prefer the same worker for a 2x2 block of sibling tiles when loads tie.
    const { x, y } = body.tile;
    const preferred = this.slots[(Math.floor(x / 2) + 3 * Math.floor(y / 2)) % this.slots.length];
    const slot = this.slots.reduce((a, b) => load(a) <= load(b) ? a : b, preferred);
    const abort = () => {
      // A running render still owns its slot until the worker replies.
      slot.waiting.delete(job);
      reject(signal.reason);
    };
    signal.addEventListener('abort', abort, { once: true });
    try {
      slot.waiting.add(job);
      this.dispatch(slot);
      return await promise;
    } finally {
      signal.removeEventListener('abort', abort);
    }
  }

  /** Bound overlapping renders. A single projected tile can fill a touch device's memory. */
  private dispatch(slot: Slot) {
    if (!slot.active.size) slot.draining = false;
    if (slot.draining || slot.active.size >= 2) return;
    for (const job of slot.waiting) {
      if (TOUCH && slot.active.size && job.request.crs) return;
      slot.waiting.delete(job);
      try {
        slot.worker.postMessage(job.request);
        slot.active.set(job.request.id, job);
        if ((TOUCH && job.request.crs) || slot.active.size === 2) {
          // Drain the touch renderer so its zero-TTL resources can be released.
          slot.draining = TOUCH;
          return;
        }
      } catch (error) {
        job.reject(error);
      }
    }
  }
}
