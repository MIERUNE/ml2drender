import type { View } from './api.ts';
import { attachMapCanvas, type MapCanvasController, type MapCanvasOptions, type MapCanvasSession, type ViewportSize } from './browser.ts';
import { defaultLang } from './ideographs.ts';
import { createMapSession, type GlyphLoader, type SessionOptions } from './index.ts';
import { BROWSER_MEMORY_LIMIT, supportsMemoryLimit } from './wasm-memory.ts';
import type { WorkerReady, WorkerStart } from './map-worker.ts';
import type { MapSession, MapSnapshot, SubmitOutcome } from './session.ts';
import { createWorkerSession, type WorkerMapSession } from './worker-session.ts';

/** What the map shows: a snapshot whose view leaves the size to the canvas. */
export type BrowserMapState = Omit<MapSnapshot, 'view'> & Pick<View, 'center' | 'zoom' | 'bearing'>;

/** Options for {@link createBrowserMap}. */
export type BrowserMapOptions = BrowserMapState & BrowserSessionOptions
  & Omit<MapCanvasOptions, 'presenter' | 'getView' | 'onViewChange' | 'onResize' | 'onError'> & {
    canvas: HTMLCanvasElement;
    /** Called with each camera of a gesture, after the map has taken it. */
    onViewChange?: (view: View) => void;
    /** Receives every settled submission. By default a rejection is logged. */
    onSubmit?: (outcome: SubmitOutcome) => void;
  };

/** A map shown by {@link createBrowserMap}. */
export interface BrowserMap {
  readonly session: BrowserSession;
  readonly controller: MapCanvasController;
  /** Replace the given parts of the map and keep the rest. Gestures, and updates of only `center`, `zoom` or
   * `bearing`, do not read the other parts again. After editing one of those in place, pass it here. */
  update(next: Partial<BrowserMapState>): void;
  /** Release the canvas, the session and its worker. Safe to repeat. */
  dispose(): void;
}

/** A failed download is only requested again by a later draw, which a map at rest never makes. */
const LOADING_REDRAW_MS = 5000;

function serveGlyphs(loadGlyphs: GlyphLoader): { port: MessagePort; close: () => void } {
  const { port1, port2 } = new MessageChannel();
  const active = new Map<number, AbortController>();
  port1.onmessage = async ({ data: { id, requests, cancel } }) => {
    if (cancel) return void active.get(id)?.abort();
    const controller = new AbortController();
    active.set(id, controller);
    try {
      port1.postMessage({ id, glyphs: await loadGlyphs(requests, controller.signal) });
    } catch (error) {
      port1.postMessage({ id, error: error instanceof Error ? error.message : String(error) });
    } finally {
      active.delete(id);
    }
  };
  return {
    port: port2,
    close() {
      port1.close();
      for (const controller of active.values()) controller.abort();
    },
  };
}

/** A session for one page. Coordinates are available at once in either case. `await` feature queries. */
export type BrowserSession = MapSession | WorkerMapSession;

export type BrowserSessionOptions = Omit<SessionOptions, 'reusePixelBuffer' | 'memoryLimit'> & {
  /** Maximum linear memory per Wasm instance, in bytes. Defaults to 512 MiB, as large HiDPI screens can
   * need more than the 128 MiB of other renderers. Memory grows on demand. */
  memoryLimit?: number;
  /** Where the map is drawn. `'worker'` (default) starts a worker of its own and keeps the page responsive.
   * `'main'` draws on the calling thread, such as where workers are not allowed. Never chosen automatically. */
  execution?: 'worker' | 'main';
};

/**
 * Create a map session that draws in a worker. `dispose()` also ends the worker.
 * `loadResource` and `loadGlyphs` keep running on the calling thread. `cache.shared` requires `execution: 'main'`.
 * If the worker cannot start, `onError` receives the error and the session is disposed.
 */
export function createBrowserSession({ execution = 'worker', ...options }: BrowserSessionOptions = {}): BrowserSession {
  if (options.memoryLimit === undefined && supportsMemoryLimit(options.wasm)) {
    options.memoryLimit = BROWSER_MEMORY_LIMIT;
  }
  if (execution === 'main') return createMapSession(options);
  if (execution !== 'worker') throw new TypeError("execution must be 'worker' or 'main'");
  const { loadResource, loadGlyphs, onError, onResourceError, immutable, ...rest } = options;
  if (options.cache?.shared) throw new TypeError("cache.shared requires execution: 'main'");
  // Bundlers look for exactly this expression. The package build renames the file to .js.
  const worker = new Worker(new URL('./map-worker.ts', import.meta.url), { type: 'module' });
  const glyphs = loadGlyphs && serveGlyphs(loadGlyphs);
  // A worker cannot see the lang of the page.
  const start: WorkerStart = {
    mapWorker: 1, options: { ...rest, localIdeographLang: rest.localIdeographLang ?? defaultLang() },
    baseUrl: globalThis.document?.baseURI, glyphs: glyphs?.port,
  };
  try {
    worker.postMessage(start, glyphs ? [glyphs.port] : []);
  } catch (error) {
    worker.terminate();
    throw error;
  }
  // Until the worker listens, an error means that it never will. Settle what waits for it.
  const failed = (event: Event) => {
    event.stopImmediatePropagation();
    const reason = 'message' in event && event.message ? `: ${event.message}` : '';
    dispose();
    (onError ?? console.error)(new Error(`The map worker could not start${reason}`));
  };
  const started = ({ data }: MessageEvent) => {
    if (data === ('ready' satisfies WorkerReady)) settle();
  };
  const settle = () => {
    worker.removeEventListener('error', failed);
    worker.removeEventListener('message', started);
  };
  worker.addEventListener('error', failed);
  worker.addEventListener('message', started);
  const session = createWorkerSession(worker, { loadResource, onError, onResourceError, immutable, wasm: rest.wasm });
  let disposed = false;
  function dispose() {
    disposed = true;
    settle();
    session.dispose();
    glyphs?.close();
    worker.terminate();
  }
  return {
    ...session,
    dispose,
    async render(nowMs, hints) {
      try {
        return await session.render(nowMs, hints);
      } catch (error) {
        if (disposed) return undefined; // Not a failure of the draw.
        throw error;
      }
    },
  };
}

/**
 * Show an interactive map on a canvas, drawn in a worker by default. The map owns its camera:
 * read it through `onViewChange` and move it with `update`.
 *
 * @example
 * ```ts
 * const map = createBrowserMap({ canvas, style, center: [139.76, 35.68], zoom: 12 });
 * map.update({ zoom: 14 });
 * ```
 */
export function createBrowserMap(options: BrowserMapOptions): BrowserMap {
  const {
    canvas, onViewChange, onSubmit,
    style, crs, center, zoom, bearing, overlays, images, slots, globalState, featureState, sourceVersions,
    projection, interactive, dragRotate, inertia, pixelPan, adaptivePixelRatio, doubleClickZoom, keyboard,
    reducedMotion, pixelRatio, now, scheduleFrame, cancelFrame, ResizeObserver, ...sessionOptions
  } = options;
  let state: BrowserMapState = { style, crs, center, zoom, bearing, overlays, images, slots, globalState, featureState, sourceVersions };
  let size: ViewportSize | undefined;
  const session = createBrowserSession(sessionOptions);

  const view = (): View | undefined => size && { center: [...state.center], zoom: state.zoom, bearing: state.bearing, ...size };
  // Whether anything but the camera and size may have changed since the last full submission.
  let changed = true;
  // Gestures need the projection math of a presented frame on the new grid.
  let gridRevision = crs ? Infinity : 0;
  let latest: Promise<SubmitOutcome> | undefined;
  // Until a declaration is accepted there is none to move.
  let lastValid: View | undefined;
  const submit = () => {
    const current = view();
    if (!current) return;
    const { center: _c, zoom: _z, bearing: _b, ...declared } = state;
    const submission = changed || !lastValid ? session.submit({ ...declared, view: current }) : session.submitView(current);
    latest = submission;
    changed = false;
    void submission.then(outcome => {
      if (outcome.status === 'disposed') return;
      if ('revision' in outcome) {
        lastValid = current;
      }
      if (latest === submission) {
        if (gridRevision === Infinity) gridRevision = 'revision' in outcome ? outcome.revision : 0;
        // A rejected center can have no forward projection. Keep gestures usable.
        if (outcome.status === 'rejected' && state.crs && lastValid) {
          const { center, zoom, bearing } = lastValid;
          state = { ...state, center, zoom, bearing };
        }
      }
      if (onSubmit) onSubmit(outcome);
      else if (outcome.status === 'rejected') console.error('Map update rejected', outcome.diagnostics);
    }, sessionOptions.onError ?? console.error);
  };
  let retry: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  const drawn: MapCanvasSession = {
    ...session,
    async render(nowMs, hints) {
      clearTimeout(retry);
      const frame = await session.render(nowMs, hints);
      clearTimeout(retry);
      if (frame?.isLoading && !disposed) retry = setTimeout(() => controller.scheduleDraw(), LOADING_REDRAW_MS);
      return frame;
    },
  };
  const controller = attachMapCanvas(drawn, canvas, {
    projection, interactive, dragRotate, inertia, pixelPan, adaptivePixelRatio, doubleClickZoom, keyboard,
    reducedMotion, pixelRatio, now, scheduleFrame, cancelFrame, ResizeObserver,
    onError: sessionOptions.onError,
    getView: () => gridRevision > (session.presented.getSnapshot()?.revision ?? 0) ? undefined : view(),
    onResize(next) { size = next; submit(); },
    onViewChange(next) {
      state = { ...state, center: next.center, zoom: next.zoom, bearing: next.bearing };
      submit();
      onViewChange?.(next);
    },
  });
  return {
    session, controller,
    update(next) {
      if ('crs' in next) {
        controller.motion.cancel();
        gridRevision = Infinity;
      }
      state = { ...state, ...next };
      const keys = Object.keys(next);
      if (!keys.length || keys.some(key => key !== 'center' && key !== 'zoom' && key !== 'bearing')) changed = true;
      submit();
    },
    dispose() {
      disposed = true;
      clearTimeout(retry);
      controller.dispose();
      session.dispose();
    },
  };
}
