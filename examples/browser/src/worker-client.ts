import type { Crs, SourceTile, Tile } from '@ml2drender/wasm';
import type { StyleSpecification } from 'maplibre-gl';
import type { ContinuousView, GlyphOptions, TileImage, WorkerModule, WorkerRequest, WorkerResponse } from './render-worker';

type SourceData = Pick<Extract<WorkerResponse, { kind: 'source' }>, 'data' | 'renderMs'>;

// Each worker's WASM memory stays at its peak (hundreds of MB for a dense style in a projected CRS). Touch devices,
// whose browsers kill a page sooner, get one worker. Keep compiled styles and a few recently fetched response bodies,
// releasing decoded tiles after each pair. Desktop workers already retain their renderer.
const TOUCH = matchMedia('(pointer: coarse)').matches;
const MAX_WORKERS = TOUCH ? 1 : 4;
const CACHE = TOUCH ? { ttlMs: 0, reuseStyle: true } : { ttlMs: Infinity };
// Leave a core for the main thread and MapLibre's own workers.
const WORKER_COUNT = Math.min(MAX_WORKERS, Math.max(1, (navigator.hardwareConcurrency || 2) - 1));

interface Job {
  request: Exclude<WorkerRequest, { kind: 'init' | 'clear' | 'cancel' }>;
  signal: AbortSignal;
  resolve: (tile: TileImage | SourceData) => void;
  reject: (error: unknown) => void;
}

function isMercatorTile({ request }: Job) {
  return request.kind === 'render' && !request.crs;
}

interface Slot {
  worker: Worker;
  active: Map<number, Job>;
  waiting: Set<Job>;
  draining: boolean;
  initializing?: { resolve: () => void; reject: (error: Error) => void };
}

/** The GPU renderer failed, as opposed to the style or the network. */
export class GpuError extends Error {}

function responseError({ message, gpu }: Extract<WorkerResponse, { kind: 'error' }>) {
  return gpu ? new GpuError(message) : new Error(message);
}

/** Owns a pool of render workers so the map only deals with images and style changes. */
export class TileWorker {
  /** Worker messages arrive in order, so the module is available before the first style. */
  setModule(wasm: WebAssembly.Module) {
    const params = new URLSearchParams(globalThis.location?.search);
    const trace = params.get('trace') === '1';
    const sharedGlyphs = params.get('sharedGlyphs') === '1';
    this.module = { kind: 'module', wasm, trace, sharedGlyphs };
    for (const slot of this.slots) slot.worker.postMessage(this.module);
  }

  private module?: WorkerModule;
  private readonly slots: Slot[] = [];
  private readonly limit: number;
  onInvalidate?: () => void;
  onDownloadError?: (message: string) => void;
  private generation = 0;
  private nextId = 0;

  constructor(workers = WORKER_COUNT) {
    this.limit = Math.min(workers, WORKER_COUNT);
  }

  /** Start loading worker scripts while Wasm compiles. A single camera uses one worker. */
  prepare(continuous: boolean) {
    const count = continuous ? 1 : this.limit;
    while (this.slots.length < count) {
      const slot: Slot = {
        active: new Map(),
        waiting: new Set(),
        draining: false,
        worker: new Worker(new URL('./render-worker.ts', import.meta.url), { type: 'module' }),
      };
      this.slots.push(slot);
      slot.worker.onmessage = (event: MessageEvent<WorkerResponse>) => {
        const response = event.data;
        if (response.generation !== this.generation) {
          if (response.kind === 'image') response.bitmap.close();
          return;
        }
        if (response.kind === 'invalidate') {
          this.onInvalidate?.();
        } else if (response.kind === 'download-error') {
          this.onDownloadError?.(response.message);
        } else if (response.kind === 'ready') {
          slot.initializing?.resolve();
          slot.initializing = undefined;
        } else if (response.kind === 'error' && response.id === undefined) {
          slot.initializing?.reject(responseError(response));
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
            job.reject(responseError(response));
          } else {
            job.resolve(response);
          }
          this.dispatch(slot, response.kind === 'image' && !job.signal.aborted && isMercatorTile(job));
        }
      };
      slot.worker.onerror = (event) => {
        const error = new Error(event.message);
        this.rejectAll(slot, error);
      };
      if (this.module) slot.worker.postMessage(this.module);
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

  /** Stops the workers and frees their memory. The object cannot be used again. */
  dispose() {
    for (const slot of this.slots) {
      this.rejectAll(slot, new Error('Disposed'));
      slot.worker.terminate();
    }
  }

  clear() {
    const generation = ++this.generation;
    for (const slot of this.slots) {
      this.rejectAll(slot, new Error('Style changed'));
      slot.worker.postMessage({ kind: 'clear', generation } satisfies WorkerRequest);
    }
  }

  async init(style: StyleSpecification, continuous = false, glyphs?: GlyphOptions, gpu = false): Promise<void> {
    this.prepare(continuous);
    const replaced = new Error('Style changed');

    const generation = ++this.generation;
    const initSlots = continuous ? this.slots.slice(0, 1) : this.slots;
    for (const slot of this.slots) this.rejectAll(slot, replaced);
    if (continuous) {
      // Continuous and globe views only render on worker zero; release prior state on idle workers.
      for (const slot of this.slots.slice(1)) {
        slot.worker.postMessage({ kind: 'clear', generation } satisfies WorkerRequest);
      }
    }
    await Promise.all(initSlots.map((slot, index) => new Promise<void>((resolve, reject) => {
      slot.initializing = { resolve, reject };
      // One persistent renderer owns the placement history for this camera.
      const progressive = continuous && index === 0;
      const animate = progressive && !matchMedia('(prefers-reduced-motion: reduce)').matches;
      const cache = progressive ? { ttlMs: Infinity } : CACHE;
      slot.worker.postMessage({ kind: 'init', generation, style, cache, glyphs, gpu, continuous: progressive, symbolFadeDuration: animate ? 180 : 0 } satisfies WorkerRequest);
    })));
  }

  /** A tile of the Web Mercator grid, or with `crs` of that CRS's grid. */
  render(tile: Tile, crs: Crs | undefined, signal: AbortSignal): Promise<TileImage> {
    return this.request({ kind: 'render', tile, crs }, signal) as Promise<TileImage>;
  }

  renderView(view: ContinuousView, crs: Crs | undefined, signal: AbortSignal): Promise<TileImage> {
    return this.request({ kind: 'view', view, crs }, signal) as Promise<TileImage>;
  }

  /** A tile of a source of the style in `crs` (see `ProjectedRenderer.getTile`). */
  getTile(tile: SourceTile, crs: Crs, signal: AbortSignal): Promise<SourceData> {
    return this.request({ kind: 'source', tile, crs }, signal) as Promise<SourceData>;
  }

  private async request(body: { kind: 'view'; view: ContinuousView; crs?: Crs } | { kind: 'render'; tile: Tile; crs?: Crs } | { kind: 'source'; tile: SourceTile; crs: Crs }, signal: AbortSignal) {
    signal.throwIfAborted();
    const { promise, resolve, reject } = Promise.withResolvers<TileImage | SourceData>();
    const job = { request: { ...body, generation: this.generation, id: ++this.nextId }, signal, resolve, reject };
    const load = (slot: Slot) => slot.waiting.size + slot.active.size;
    // Prefer the same worker for a 2x2 block of sibling tiles when loads tie.
    // Successive views prefer worker zero to reuse decoded tiles and buckets.
    let slot = this.slots[0];
    if (body.kind !== 'view') {
      const { x, y } = body.tile;
      const preferred = this.slots[(Math.floor(x / 2) + 3 * Math.floor(y / 2)) % this.slots.length];
      slot = this.slots.reduce((a, b) => load(a) <= load(b) ? a : b, preferred);
    }
    const abort = () => {
      // A running render still owns its slot until the worker replies.
      slot.waiting.delete(job);
      if (slot.active.has(job.request.id)) {
        const { generation, id } = job.request;
        slot.worker.postMessage({ kind: 'cancel', generation, id } satisfies WorkerRequest);
      }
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
  private dispatch(slot: Slot, refilling = false) {
    if (!slot.active.size) slot.draining = false;
    if (slot.draining) return;
    // Start with a pair. Only a successful desktop Mercator tile can open
    // two more slots, and only while all jobs on this worker are Mercator tiles.
    let expand = refilling && !TOUCH && Array.from(slot.active.values()).every(isMercatorTile);
    for (const job of slot.waiting) {
      expand &&= isMercatorTile(job);
      if (slot.active.size >= (expand ? 4 : 2)) return;
      if (TOUCH && slot.active.size && job.request.crs) return;
      slot.waiting.delete(job);
      try {
        slot.worker.postMessage(job.request);
        slot.active.set(job.request.id, job);
        if (TOUCH && (job.request.crs || slot.active.size === 2)) {
          // Drain the touch renderer so its zero-TTL resources can be released.
          slot.draining = true;
          return;
        }
      } catch (error) {
        job.reject(error);
      }
    }
  }
}
