import {
  type Backend, type CameraMath, type CoreBox, type CoreState, type CoreView,
  type FeatureIndex, type FrameOptions, type RenderResult, resourceBytes, type ResourceFailure,
  type ScreenCamera, type StyleSnapshot, throwIfAborted, type TileRetention,
} from './api.ts';
import { Arrivals, glyphPattern } from './arrivals.ts';
import { RenderDownloads, type SharedDownload, waitFor } from './downloads.ts';
import { forgetFeatureState, syncFeatureState } from './feature-state.ts';
import { clearUpdate, getUpdateToken, patchPixelBuffer, readUpdate, recordUpdate } from './frame-update.ts';
import { HostImages, isSimpleLosslessWebp } from './host-images.ts';
import type { IdeographFont, Ideographs } from './ideographs.ts';
import { equalBytes, syncImages, type ImageSet } from './images.ts';
import type { GlyphLoader, GlyphRequest, InitOptions, RetryPolicy } from './index.ts';
import type { WasmCache } from './shared-cache.ts';
import type { StyleEdit } from './snapshot.ts';
import {
  assertDrawable, cachedStyle, compileHandle, discardInstance, isLocalStyle,
  type LocalStyle, MAX_RETRY_MS, OVERLAP_RENDERS, packCodepoints, panView, PART_BYTES,
  type PixelPan, projections, readGlyphNeeds, screenCamera, styles, takeFeatureIndex,
  type ViewArgs, viewArgs, type WasmExports, WOFF2_SIGNATURE,
} from './wasm-bridge.ts';
import {
  brokenInstances, check, encoder, markTrap, numericOutput, outputText, withBytes, withOutput, withText,
} from './wasm-memory.ts';

// A CJK view needs over a hundred glyph ranges. Each one can move every label,
// so drawing for each costs seconds on a slow device without helping the reader.
const GLYPH_REDRAW_MS = 100;

/** A WASM renderer shared by overlapping renders; freed once retired and idle. */
interface Core {
  previousOutput?: symbol;
  pixelBuffer?: Uint8Array<ArrayBuffer>;
  pixelWidth?: number;
  handle: number;
  createdAt: number;
  active: number;
  sharingViews?: boolean;
  hasExportSource: boolean;
  retired: boolean;
  subscriptions?: Map<Download, Subscription>;
  /** When the last draw ended, for spacing redraws while glyphs arrive. */
  drawnAt?: number;
  /** A redraw waiting for more glyphs. */
  glyphRedraw?: ReturnType<typeof setTimeout>;
  backgroundErrors?: Map<string, unknown>;
  /** When to request a failed background download again. */
  retries?: Map<string, { failures: number; at: number }>;
  uses: number;
  pending: Requests;
  pendingGlyphs: GlyphRequests;
  lastGlobalState?: string | null;
}

/** A background download that a core draws again for. */
interface Subscription { url?: string; glyphFonts?: readonly string[]; needed: boolean; controller: AbortController }

/** A download that renders share. */
interface Download extends SharedDownload {
  /** The newest ticket of each core that takes the result. */
  waiters: Map<Core, number>;
}

interface PendingRequest extends Download {
  glyphWaiters?: Set<Arrivals>;
}

interface PendingGlyphBatch extends Download {
  requests: GlyphRequest[];
  covered: Map<string, Set<number>>;
}

type Requests = Map<string, PendingRequest>;
type GlyphRequests = Set<PendingGlyphBatch>;

// A host loader can throw before returning its promise. Background requests
// must still go through watch() for error reporting and the retry policy.
function backgroundLoader<A extends unknown[], T>(load: (...args: A) => Promise<T>): (...args: A) => Promise<T> {
  return (...args) => {
    try { return load(...args); }
    catch (error) { return Promise.reject(error); }
  };
}

function join(download: Download, core: Core, ticket: number): void {
  download.waiters.set(core, Math.max(download.waiters.get(core) ?? 0, ticket));
}

/** Whether the last render on a retired core has ended, which frees it. */
function released(core: Core): boolean {
  return core.retired && core.active === 0;
}

/** Hand a download to every core that waits for it. A failed sibling request may have released some. */
function deliver(w: WasmExports, waiters: Map<Core, number>, provide: (handle: number) => void): void {
  for (const [core, ticket] of waiters) {
    if (released(core)) continue;
    w.renderer_set_ticket(core.handle, ticket);
    provide(core.handle);
  }
}

/** The core in WASM, with resources fetched once for overlapping renders. */
export class WasmBackend implements Backend {
  /** Each draw waits on its own downloads, which overlapping draws share. */
  readonly concurrentDraws = true;
  /** The core accepting new renders. */
  private core?: Core;
  /** A trap (Rust panic or out of memory) left the WASM instance in an unknown state. */
  private broken?: unknown;
  /** Whether `dispose()` has been called. */
  private disposed = false;
  /** Downloads shared across overlapping zero-TTL batches. */
  private readonly pending: Requests = new Map();
  private readonly pendingGlyphs: GlyphRequests = new Set();
  /** Tickets of the renders in progress: WASM keeps the tiles they need (`renderer_set_ticket`). */
  private readonly tickets = new Set<number>();
  private lastTicket = 0;
  isFading = false;
  isLoading = false;
  private readonly onInvalidate?: () => void;
  private readonly onError?: (error: unknown) => void;
  private readonly onResourceError?: InitOptions['onResourceError'];
  /** Set for a session. A failed download then neither asks for a redraw nor fails one. */
  private readonly onArrival?: () => void;
  private discovery?: { ticket: number; queued: boolean; rounds: number; timer?: ReturnType<typeof setTimeout> };
  private readonly clock: () => number;

  private readonly module: WebAssembly.Module | undefined;
  private readonly instance: Promise<WasmExports>;
  private readonly wasm: WasmExports;
  /** JSON, its bytes, or an isolated snapshot including host glyphs. */
  private style: string | Uint8Array | LocalStyle;
  private readonly reuseStyle: boolean;
  private readonly overlapGlyphs: boolean;
  private glyphPattern?: RegExp;
  private images?: ImageSet;
  snapshot: StyleSnapshot;
  private readonly loadResource: NonNullable<InitOptions['loadResource']>;
  private readonly loadGlyphs?: GlyphLoader;
  private readonly ideographs?: { font: IdeographFont; glyphs: Ideographs };
  private readonly hostImages?: HostImages;
  private readonly shared?: WasmCache;
  private readonly reuseSprites: boolean;
  readonly sourceFilters?: string;
  private readonly ttlMs: number;
  private readonly tiles: TileRetention;
  private readonly fadeDuration: number;
  private readonly queryable: boolean;
  private readonly reusePixelBuffer: boolean;
  private readonly retryPolicy: RetryPolicy;

  constructor(
    module: WebAssembly.Module | undefined,
    instance: Promise<WasmExports>,
    wasm: WasmExports,
    style: string | Uint8Array | LocalStyle,
    snapshot: StyleSnapshot,
    reuseStyle: boolean,
    loadResource: NonNullable<InitOptions['loadResource']>,
    ttlMs: number,
    tiles: TileRetention,
    fadeDuration: number,
    queryable: boolean,
    clock: () => number,
    hostImages?: HostImages,
    onInvalidate?: () => void,
    onError?: (error: unknown) => void,
    onArrival?: () => void,
    shared?: WasmCache,
    loadGlyphs?: GlyphLoader,
    reuseSprites = true,
    overlapGlyphs = false,
    ideographs?: { font: IdeographFont; glyphs: Ideographs },
    sourceFilters?: string,
    reusePixelBuffer = false,
    onResourceError?: InitOptions['onResourceError'],
    retryPolicy: RetryPolicy = 'backoff',
  ) {
    this.reusePixelBuffer = reusePixelBuffer;
    this.retryPolicy = retryPolicy;
    this.sourceFilters = sourceFilters;
    this.shared = shared;
    this.reuseSprites = reuseSprites;
    const progressiveSession = onArrival && onInvalidate;
    this.loadGlyphs = progressiveSession && loadGlyphs ? backgroundLoader(loadGlyphs) : loadGlyphs;
    this.overlapGlyphs = overlapGlyphs;
    this.ideographs = ideographs;
    this.module = module;
    this.instance = instance;
    this.wasm = wasm;
    this.style = style;
    this.snapshot = snapshot;
    if (!loadGlyphs) this.glyphPattern = glyphPattern(snapshot.glyphs);
    this.reuseStyle = reuseStyle;
    this.loadResource = progressiveSession ? backgroundLoader(loadResource) : loadResource;
    this.hostImages = hostImages;
    this.ttlMs = ttlMs;
    this.tiles = tiles;
    this.fadeDuration = fadeDuration;
    this.queryable = queryable;
    this.onInvalidate = onInvalidate;
    this.onError = onError;
    this.onResourceError = onResourceError;
    this.onArrival = onArrival;
    this.clock = clock;
  }

  async render(view: CoreView | CoreBox, state?: CoreState, signal?: AbortSignal, frame?: FrameOptions): Promise<RenderResult> {
    const nowMs = frame?.nowMs;
    if (frame?.panOrigin && this.wasm.renderer_screen_center && this.wasm.renderer_set_pixel_pan && !('projjson' in view)) {
      view = panView(view, frame.panOrigin);
    }
    let attributions: RenderResult['attributions'] = [];
    let camera: ScreenCamera | undefined;
    let index: FeatureIndex | undefined;
    let fading = false;
    let loading = false;
    const bytes = await this.run(
      view,
      new Uint8Array(),
      state ?? { globalState: null, featureState: null },
      signal,
      (isLoading) => {
        loading = isLoading;
        this.isLoading = isLoading;
      },
      (handle, oldest) => {
        // Read metadata before render replaces the shared output buffer with RGBA.
        if (this.wasm.renderer_attributions) {
          const len = this.wasm.renderer_attributions(handle);
          attributions = len === 0 ? [] : JSON.parse(outputText(this.wasm));
        }
        const result = (this.onInvalidate || this.fadeDuration || nowMs !== undefined) && !view.tiled
          ? this.wasm.renderer_render_frame_ms?.(handle, oldest, nowMs ?? performance.now(), this.fadeDuration)
            ?? this.wasm.renderer_render_frame(handle, oldest, this.fadeDuration ? (nowMs ?? performance.now()) / this.fadeDuration : NaN)
          : this.wasm.renderer_render(handle, oldest);
        fading = result === 2;
        this.isFading = fading;
        if (result && frame && !('projjson' in view)) camera = screenCamera(this.wasm, handle, view);
        if (result && this.queryable) index = takeFeatureIndex(this.wasm, handle);
        return result;
      },
    );
    return { bytes, isLoading: loading, isFading: fading, camera, index, attributions };
  }

  exportTile(box: CoreBox, source: string, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer>> {
    return this.run(box, encoder.encode(source), undefined, signal, undefined, this.wasm.renderer_export_tile);
  }

  // Encoding needs no renderer. A frame can outlive the one that drew it.
  async encode(rgba: Uint8Array<ArrayBuffer>, width: number, height: number, format: 'png' | 'webp' | { quality: number }): Promise<Uint8Array<ArrayBuffer>> {
    return this.guardInstance(() => {
      const w = this.wasm;
      const run = (ptr: number, len: number) => format === 'png'
        ? w.encode_png(ptr, len, width, height)
        : format === 'webp' ? w.encode_webp(ptr, len, width, height) : w.encode_jpeg(ptr, len, width, height, format.quality);
      let retainedPtr = 0;
      const live = this.idleCore();
      if (
        live && live.previousOutput !== undefined && w.renderer_retained_rgba
        && rgba.byteLength === width * height * 4
        && getUpdateToken(rgba.buffer) === live.previousOutput
      ) {
        const ptr = w.renderer_retained_rgba(live.handle, width, height) >>> 0;
        if (ptr && equalBytes(rgba, new Uint8Array(w.memory.buffer, ptr, rgba.byteLength))) {
          retainedPtr = ptr;
        }
      }
      const ok = retainedPtr ? run(retainedPtr, rgba.byteLength) : withBytes(w, rgba, run);
      check(this.wasm, ok);
      return withOutput(this.wasm, bytes => bytes.slice());
    });
  }

  private readCamera(ok: number): ReturnType<CameraMath['tileCamera']> {
    if (!ok) return null;
    const w = this.wasm;
    const [lng, worldY, zoom, width, height] = numericOutput(w, 5);
    return [lng, worldY, zoom, width, height];
  }

  tileCamera(z: number, x: number, y: number, size: number) {
    return this.guardWasm(() => this.readCamera(this.wasm.tile_camera(z, x, y, size)));
  }

  fitLngLat(west: number, south: number, east: number, north: number, size: number) {
    return this.guardWasm(() => this.readCamera(this.wasm.fit_lng_lat(west, south, east, north, size)));
  }

  fitSize(dx: number, dy: number, size: number): [number, number] {
    return this.guardWasm(() => {
      const w = this.wasm;
      w.fit_size(dx, dy, size);
      const [width, height] = numericOutput(w, 2);
      return [width, height];
    });
  }

  cameraBbox(x: number, y: number, zoom: number, unit: number, width: number, height: number): CoreBox['bbox'] {
    return this.guardWasm(() => {
      const w = this.wasm;
      w.camera_bbox(x, y, zoom, unit, width, height);
      const [minX, minY, maxX, maxY] = numericOutput(w, 4);
      return [minX, minY, maxX, maxY];
    });
  }

  tileMatrix(projjson: string, grid: string, z: number, x: number, y: number) {
    return this.guardWasm(() => {
      const w = this.wasm;
      const ok = withText(w, projjson, (pp, pl) =>
        withText(w, grid, (gp, gl) => w.tile_matrix(pp, pl, gp, gl, z, x, y)));
      if (!ok) throw new RangeError(outputText(this.wasm));
      const [minX, minY, maxX, maxY, aspect, unit] = numericOutput(w, 6);
      return { bbox: [minX, minY, maxX, maxY] as CoreBox['bbox'], aspect, unit };
    });
  }

  private projectionHandle(key: string): number {
    const w = this.wasm;
    const previous = projections.get(w);
    if (previous?.key === key) return previous.handle;
    const handle = withText(w, key, (ptr, len) => w.projection_new(ptr, len));
    check(w, handle);
    if (previous) w.projection_free(previous.handle);
    projections.set(w, { key, handle });
    return handle;
  }

  forward(projjson: string, lng: number, lat: number): [x: number, y: number] {
    return this.guardWasm(() => {
      const w = this.wasm;
      w.projection_forward(this.projectionHandle(projjson), lng, lat);
      const [x, y] = numericOutput(w, 2);
      return [x, y] as [x: number, y: number];
    });
  }

  inverse(projjson: string, x: number, y: number): [lng: number, lat: number] | null {
    return this.guardWasm(() => {
      const w = this.wasm;
      if (!w.projection_inverse(this.projectionHandle(projjson), x, y)) return null;
      const [lng, lat] = numericOutput(w, 2);
      return [lng, lat] as [lng: number, lat: number];
    });
  }

  validateOverlay(json: string): void {
    this.validate('validate_overlay', json);
  }

  initializeValidated(): boolean {
    const create = this.wasm.renderer_new_checked;
    if (!create || this.core || !this.ttlMs || this.sourceFilters || !(this.style instanceof Uint8Array)) return false;
    this.core = this.guardWasm(() => this.createCore([0, 0, 0, 0, 256, 256, 1, 0, 0], new Map(), new Set(), create));
    return true;
  }

  validateStyle(json: string): void {
    this.validate('validate_style', json);
  }

  private validate(method: 'validate_overlay' | 'validate_style', json: string): void {
    this.guardWasm(() => {
      const w = this.wasm;
      check(w, withText(w, json, (ptr, len) => w[method](ptr, len)));
    });
  }

  setStyle(json: string, snapshot: StyleSnapshot): void {
    this.guardWasm(() => {
      const w = this.wasm;
      const next = isLocalStyle(this.style) ? { json, glyphs: this.style.glyphs, key: Symbol() } : encoder.encode(json);
      const live = this.idleCore();
      if (live && next instanceof Uint8Array) {
        check(w, withBytes(w, next, (ptr, len) => w.renderer_set_style(live.handle, ptr, len)));
      } else {
        // Validate atomically before replacing the snapshot or retiring a busy core.
        const handle = compileHandle(w, next);
        try {
          if (live) check(w, w.renderer_set_compiled_style!(live.handle, handle));
        } finally {
          if (!brokenInstances.has(w)) w.style_free(handle);
        }
        if (!live) this.retire();
      }
      if (live) {
        live.lastGlobalState = undefined;
        forgetFeatureState(live);
        this.refreshNotifications(live);
      }
      this.releaseGlyphStyle();
      this.style = this.reuseStyle && next instanceof Uint8Array ? json : next;
      this.snapshot = snapshot;
      if (!this.loadGlyphs) this.glyphPattern = glyphPattern(snapshot.glyphs);
    });
  }

  editLayers(json: string, captured?: readonly StyleEdit[]): void {
    this.guardWasm(() => {
      const w = this.wasm;
      const bytes = encoder.encode(json);
      const live = this.idleCore();
      if (live) {
        check(w, withBytes(w, bytes, (ptr, len) => w.renderer_apply_layer_edits(live.handle, ptr, len)));
      } else {
        // Validate on a fresh core (with prior edits replayed) so invalid edits fail atomically.
        const core = this.createCore([0, 0, 0, 0, 256, 256, 1, 0, 0], new Map(), new Set());
        const { handle } = core;
        let keep = false;
        try {
          check(w, withBytes(w, bytes, (ptr, len) => w.renderer_apply_layer_edits(handle, ptr, len)));
          if (this.ttlMs > 0 && !this.core) {
            this.core = core;
            keep = true;
          } else {
            this.retire();
          }
        } finally {
          if (!keep && !brokenInstances.has(w)) w.renderer_free(handle);
        }
      }
      const edits = this.snapshot.record(json, captured);
      if (live) {
        // A deleted generation loses its selection even if the next draw
        // presents exactly the same snapshot of feature state.
        if (edits.some(e => e.type === 'remove-source')) forgetFeatureState(live);
        this.refreshNotifications(live, edits);
      }
    });
  }

  prepare(): void {
    this.guardWasm(() => {
      if (this.idleCore()) return;
      const core = this.createCore([0, 0, 0, 0, 256, 256, 1, 0, 0], new Map(), new Set());
      let keep = false;
      try {
        if (this.ttlMs > 0 && !this.core) {
          this.core = core;
          keep = true;
        } else {
          this.retire();
        }
      } finally {
        if (!keep && !brokenInstances.has(this.wasm)) this.wasm.renderer_free(core.handle);
      }
    });
  }

  setImages(images: ImageSet | undefined): void {
    this.guardWasm(() => {
      const core = this.acquire([0, 0, 0, 0, 256, 256, 1, 0, 0]);
      try {
        this.writeImages(core, images);
        this.images = images;
        this.refreshNotifications(core);
      } finally {
        if (!brokenInstances.has(this.wasm)) this.release(core);
      }
    });
  }

  private writeImages(core: Core, images?: ImageSet): void {
    const w = this.wasm;
    syncImages(core, images, (base, json, data) => {
      const result = withText(w, json, (ptr, len) => withBytes(w, data,
        (bytes, size) => w.renderer_sync_images(core.handle, base, ptr, len, bytes, size)));
      check(w, result >= 0);
      return result;
    });
  }

  private refreshNotifications(core: Core, edits?: readonly StyleEdit[]): void {
    if (!core.subscriptions?.size && !core.backgroundErrors?.size && !core.retries?.size) return;
    // Scalar paint updates cannot change visibility or glyphs. Expressions
    // and legacy functions may require new vector tile attributes.
    if (edits?.every(edit => edit.type === 'paint' && (edit.value === null || typeof edit.value !== 'object'))) {
      return;
    }

    // Rebuild URL mappings before in-flight downloads can finish. The next
    // frame starts any new requests. A shared URL keeps its subscription.
    const needed = new Set(this.wasm.renderer_needs(core.handle) ? outputText(this.wasm).split('\n') : []);
    if (this.wasm.renderer_stale(core.handle)) for (const url of outputText(this.wasm).split('\n')) needed.add(url);
    const neededFonts = new Set<string>();
    if (this.loadGlyphs) {
      const glyphCount = this.wasm.renderer_glyph_needs!(core.handle);
      if (glyphCount) for (const req of readGlyphNeeds(this.wasm, glyphCount)) neededFonts.add(req.font);
    }
    for (const sub of core.subscriptions?.values() ?? []) {
      sub.needed = sub.url !== undefined
        ? needed.has(sub.url)
        : !!sub.glyphFonts?.some(font => neededFonts.has(font));
    }
    const prune = (map: Map<string, unknown> | undefined) => {
      if (!map) return;
      for (const key of map.keys()) {
        if (key.startsWith('glyphs:')) {
          const fonts = key.slice('glyphs:'.length).split('\0');
          if (!fonts.some(font => neededFonts.has(font))) map.delete(key);
        } else if (!needed.has(key)) {
          map.delete(key);
        }
      }
    };
    prune(core.backgroundErrors);
    prune(core.retries);
  }

  retryFailed(): boolean {
    if (this.disposed || !this.core || this.core.retired) return false;
    let retried = false;
    if (this.core.retries?.size) {
      this.core.retries.clear();
      retried = true;
    }
    if (this.core.backgroundErrors?.size) {
      this.core.backgroundErrors.clear();
      retried = true;
    }
    return retried;
  }

  // Local handles are unique to this snapshot. No other renderer can hit
  // them once the JSON changes or this instance is disposed.
  private releaseGlyphStyle(): void {
    if (!isLocalStyle(this.style)) return;
    const cache = styles.get(this.wasm)?.entries;
    if (!cache) return;
    const entry = cache.get(this.style.key);
    if (entry) {
      cache.delete(this.style.key);
      if (!brokenInstances.has(this.wasm)) this.wasm.style_free(entry.handle);
    }
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.pauseDiscovery();
    const projection = projections.get(this.wasm);
    if (projection) {
      projections.delete(this.wasm);
      if (!brokenInstances.has(this.wasm)) this.wasm.projection_free(projection.handle);
    }
    this.releaseGlyphStyle();
    this.style = '';
    const abort = new DOMException('Renderer has been disposed.', 'AbortError');
    if (this.core) {
      for (const entry of this.core.pending.values()) entry.controller.abort(abort);
      this.core.pending.clear();
      for (const entry of this.core.pendingGlyphs) entry.controller.abort(abort);
      this.core.pendingGlyphs.clear();
      this.retire();
    }
    for (const entry of this.pending.values()) entry.controller.abort(abort);
    this.pending.clear();
    for (const entry of this.pendingGlyphs) entry.controller.abort(abort);
    this.pendingGlyphs.clear();
  }

  private guardWasm<T>(fn: () => T): T {
    this.assertUsable();
    return this.guardInstance(fn);
  }

  private guardInstance<T>(fn: () => T): T {
    this.assertInstance();
    try {
      return fn();
    } catch (error) {
      this.noteCrash(error);
      throw error;
    }
  }

  private noteCrash(error: unknown): void {
    if (!(error instanceof WebAssembly.RuntimeError)) return;
    this.broken = error;
    discardInstance(this.module, this.instance, this.wasm);
  }

  private assertUsable() {
    if (this.disposed) {
      throw new Error('Renderer has been disposed');
    }
    this.assertInstance();
  }

  private assertInstance() {
    if (this.broken || brokenInstances.has(this.wasm)) {
      throw new Error('The renderer crashed earlier; create a new one', { cause: this.broken });
    }
  }

  /** Point a core at `view`. */
  private setView(handle: number, view: (CoreView & { pan?: PixelPan }) | CoreBox, projjsonBytes?: Uint8Array) {
    const w = this.wasm;
    if (!('projjson' in view)) {
      if (view.pan && w.renderer_set_pixel_pan) {
        const { origin, dx, dy } = view.pan;
        return w.renderer_set_pixel_pan(handle, view.lng, view.lat, view.zoom, view.width, view.height,
          view.pixelRatio, ...origin, dx, dy);
      }
      return w.renderer_set_view(handle, ...viewArgs(view));
    }
    const { bbox, bearing, width, height, pixelRatio, margin, tiled } = view;
    const ok = withBytes(w, projjsonBytes ?? encoder.encode(view.projjson), (ptr, len) =>
      w.renderer_set_projected_view(handle, ptr, len, ...bbox, bearing, width, height, pixelRatio, margin, Number(tiled)));
    check(w, ok);
  }

  private setState(core: Core, state: CoreState) {
    const w = this.wasm;
    const { handle } = core;
    if (core.lastGlobalState !== state.globalState) {
      const globalBytes = state.globalState !== null ? encoder.encode(state.globalState) : new Uint8Array();
      check(w, withBytes(w, globalBytes, (ptr, len) => w.renderer_set_global_state(handle, ptr, len)));
      core.lastGlobalState = state.globalState;
    }
    syncFeatureState(core, state.featureState, (base, json) => {
      const result = withText(w, json, (ptr, len) =>
        w.renderer_sync_feature_states?.(handle, base, ptr, len)
        ?? (w.renderer_set_feature_states(handle, ptr, len) ? 0 : -1));
      check(w, result >= 0);
      return result;
    });
  }

  /** The fetch loop of `view` for the export source `source` (empty: none), then `finish(handle, oldest)`'s output. */
  private async run(
    view: CoreView | CoreBox,
    source: Uint8Array,
    state: CoreState | undefined,
    signal: AbortSignal | undefined,
    onLoading: ((loading: boolean) => void) | undefined,
    finish: (handle: number, oldest: number) => number,
  ): Promise<Uint8Array<ArrayBuffer>> {
    try {
      return await this.runOnce(view, source, state, signal, onLoading, finish);
    } catch (error) {
      this.noteCrash(error);
      throw error;
    }
  }

  private async runOnce(
    view: CoreView | CoreBox,
    source: Uint8Array,
    state: CoreState | undefined,
    signal: AbortSignal | undefined,
    onLoading: ((loading: boolean) => void) | undefined,
    finish: (handle: number, oldest: number) => number,
  ): Promise<Uint8Array<ArrayBuffer>> {
    throwIfAborted(signal);
    assertDrawable(view);
    const w = this.wasm;
    const core = this.acquire(viewArgs(view));
    const ticket = ++this.lastTicket;
    this.tickets.add(ticket);
    let arrivals: Arrivals | undefined;
    let downloads: RenderDownloads | undefined;
    let prepared = false;
    try {
      const notify = !view.tiled && !source.length ? this.onInvalidate : undefined;
      this.pauseDiscovery();
      if (notify && core.backgroundErrors?.size) {
        // Report the first failure as before, after any style change has
        // filtered out failures for URLs that are no longer needed.
        const error = core.backgroundErrors.values().next().value;
        core.backgroundErrors.clear();
        throw error;
      }
      const overlap = !notify && !source.length && this.overlapGlyphs && (this.loadGlyphs || this.glyphPattern);
      if ('projjson' in view && core.active > 1 && !core.sharingViews && w.renderer_reuse_projected_views) {
        w.renderer_reuse_projected_views(core.handle, 1);
        core.sharingViews = true;
      }
      const projjsonBytes = 'projjson' in view ? encoder.encode(view.projjson) : undefined;
      // Other renders may move the camera while this one awaits resources.
      for (let round = 0; ; round++) {
        throwIfAborted(signal);
        this.assertUsable();
        this.setView(core.handle, view, projjsonBytes);
        if (state !== undefined) this.setState(core, state);
        if (source.length > 0 || core.hasExportSource) {
          check(w, withBytes(w, source, (ptr, len) => w.renderer_set_export_source(core.handle, ptr, len)));
          core.hasExportSource = source.length > 0;
        }
        w.renderer_set_ticket(core.handle, ticket);
        if (this.ideographs && !source.length) this.drawIdeographs(core, this.ideographs);
        const subscriptions = notify && core.subscriptions;
        const progressive = subscriptions?.size ? w.renderer_progressive_needs : undefined;
        const urlCount = (progressive ?? w.renderer_needs)(core.handle);
        const urls = urlCount ? outputText(w).split('\n') : [];
        if (progressive && subscriptions) {
          // Only keep listening for possible previews. follow() renews direct
          // and stale requests below, including a pan back to a pending tile.
          const previews = urls.length > urlCount ? new Set(urls.splice(urlCount)) : undefined;
          for (const sub of subscriptions.values()) {
            sub.needed = sub.url !== undefined ? (previews?.has(sub.url) ?? false) : false;
          }
        } else if (subscriptions) {
          for (const sub of subscriptions.values()) sub.needed = false;
        }
        // In a blocking draw, a batch before the last tile with labels would only add another.
        const wait = arrivals?.loadingGlyphs ||
          (overlap && urls.length > 0 && this.loadGlyphs && w.renderer_labels_pending!(core.handle));
        const glyphCount = this.loadGlyphs && !wait ? w.renderer_glyph_needs!(core.handle) : 0;
        const glyphRequests = glyphCount ? readGlyphNeeds(w, glyphCount) : [];
        const total = urls.length + glyphRequests.length;
        if (!source.length) onLoading?.(!!notify && total > 0);
        if (total === 0 && !arrivals?.loadingGlyphs) break;
        if (notify) {
          for (const url of urls) this.follow(core, url, ticket, notify, !!this.onArrival);
          if (glyphRequests.length) this.followGlyphs(core, glyphRequests, ticket, notify, !!this.onArrival);
          break;
        }
        // A glyph request may join multiple batches. Early arrivals span rounds.
        if (signal || urls.length > 1 || glyphRequests.length) downloads ??= new RenderDownloads(signal);
        let loading: Promise<unknown>;
        if (overlap && (arrivals || (urls.length > 0 && total > 1))) {
          arrivals ??= new Arrivals((this.ttlMs === 0 ? 1 : 32) * 1024 * 1024,
            url => this.snapshot.isTileDocument(url));
          loading = arrivals.wait(urls, this.glyphPattern,
            (url, cache) => this.fetch(core, url, ticket, downloads, cache),
            glyphRequests.length ? () => this.fetchGlyphBatches(core, glyphRequests, ticket, downloads) : undefined);
        } else {
          if (round >= 32) throw new Error('Resource requests did not settle');
          const pending = urls.map((url) => this.fetch(core, url, ticket, downloads));
          if (glyphRequests.length) pending.push(...this.fetchGlyphBatches(core, glyphRequests, ticket, downloads));
          loading = Promise.all(pending);
        }
        // Give cache hits a chance to finish. Only start CPU work after the loader has
        // started, and never paint a core another draw may have moved in the meantime.
        // The URL check avoids timers for unrelated loads. The core verifies dependencies
        // again before painting, including URLs shared by a glyph range and a source.
        if (overlap && view.tiled && !prepared && core.active === 1 && w.renderer_prepare_base &&
            (this.ttlMs === 0 ? core.uses === 1 : w.renderer_discard_base) &&
            (urls.length ? urls.every(url => this.glyphPattern?.test(url)) : glyphRequests.length || arrivals?.loadingGlyphs)) {
          const uses = core.uses;
          let timer: ReturnType<typeof setTimeout> | undefined;
          try {
            const slow = new Promise<boolean>(resolve => { timer = setTimeout(() => resolve(true), 1); });
            if (await Promise.race([loading.then(() => false), slow]) && !signal?.aborted &&
                !this.disposed && !core.retired && core.uses === uses && !brokenInstances.has(w)) {
              prepared = !!w.renderer_prepare_base(core.handle);
            }
          } finally {
            clearTimeout(timer);
          }
        }
        await loading;
      }
      throwIfAborted(signal);
      this.assertUsable();
      arrivals?.close();
      const arrived = this.onArrival ?? this.onInvalidate;
      if (arrived && !view.tiled && !source.length && w.renderer_stale(core.handle)) {
        for (const url of outputText(w).split('\n')) this.follow(core, url, ticket, arrived, true);
      }
      // Tickets increase, so the first in the set is the oldest in progress.
      const oldest = this.tickets.values().next().value!;
      // Link successive outputs in actual draw order, even if a caller drops a frame.
      const previous = core.previousOutput;
      core.previousOutput = undefined;
      check(w, finish(core.handle, oldest));
      if (notify) {
        // This picture includes every glyph that has arrived.
        clearTimeout(core.glyphRedraw);
        core.glyphRedraw = undefined;
        core.drawnAt = performance.now();
        if (this.onArrival && this.isLoading) this.discovery = { ticket, queued: false, rounds: 0 };
      }
      const update = !view.tiled && !source.length && w.out_update?.();
      const width = Math.round(view.width * view.pixelRatio);
      return withOutput(w, bytes => {
        const raw = update ? readUpdate(w.memory.buffer, update) : undefined;
        let out: Uint8Array<ArrayBuffer>;
        if (this.reusePixelBuffer && !source.length) {
          const canPatch = raw !== undefined && raw.count >= 0 && raw.dx === 0 && raw.dy === 0
            && previous !== undefined && core.pixelBuffer?.byteLength === bytes.byteLength
            && core.pixelWidth === width;
          if (canPatch) {
            out = core.pixelBuffer!;
            patchPixelBuffer(out, bytes, width, raw.rects);
          } else {
            if (core.pixelBuffer?.byteLength === bytes.byteLength) {
              out = core.pixelBuffer;
              out.set(bytes);
            } else {
              out = bytes.slice();
              core.pixelBuffer = out;
            }
            core.pixelWidth = width;
          }
          if (raw) core.previousOutput = recordUpdate(out.buffer, raw, previous);
          else clearUpdate(out.buffer);
        } else {
          out = bytes.slice();
          if (raw) core.previousOutput = recordUpdate(out.buffer, raw, previous);
        }
        return out;
      });
    } catch (error) {
      arrivals?.close();
      // Mark the instance before release tries to trim tiles or free the core.
      markTrap(w, error);
      if (prepared && !brokenInstances.has(w)) w.renderer_discard_base?.(core.handle, ticket);
      downloads?.cancel(error);
      throw error;
    } finally {
      downloads?.close();
      this.tickets.delete(ticket);
      if (!brokenInstances.has(w)) this.release(core);
    }
  }

  pauseDiscovery(): void {
    if (this.discovery?.timer !== undefined) clearTimeout(this.discovery.timer);
    this.discovery = undefined;
  }

  // A progressive session owns one camera. Between draws, advance the resource
  // graph on the same core and ticket without producing another frame. The host
  // remains in charge of scheduling draws and publishing their feature indices.
  private discover(core: Core, url: string): void {
    const pass = this.discovery;
    const notify = this.onInvalidate;
    if (!pass || !notify || pass.queued || pass.rounds >= 32) return;
    // As in Arrivals, group nearby tile arrivals into one label scan. Don't
    // wait for other sources to start tiles or for a timer after the last tile.
    const batch = core.pending.size > 0 && !this.snapshot.isTileDocument(url);
    if (batch && pass.timer !== undefined) return;
    const advance = () => {
      pass.timer = undefined;
      pass.queued = false;
      if (pass !== this.discovery || this.disposed || core.retired || core.active || brokenInstances.has(this.wasm)) return;
      // Bound work even for an immediately resolving loader that never settles.
      pass.rounds++;
      try {
        const w = this.wasm;
        const urls = w.renderer_needs(core.handle) ? outputText(w).split('\n') : [];
        const count = this.loadGlyphs ? w.renderer_glyph_needs!(core.handle) : 0;
        const glyphs = count ? readGlyphNeeds(w, count) : [];
        for (const next of urls) {
          if (pass !== this.discovery || core.retired) return;
          if (!core.retries?.has(next)) this.follow(core, next, pass.ticket, notify, true);
        }
        if (glyphs.length && pass === this.discovery && !core.retired) {
          this.followGlyphs(core, glyphs, pass.ticket, notify, true);
        }
      } catch (error) {
        this.noteCrash(error);
        this.onError?.(error);
      }
    };
    if (batch) {
      pass.timer = setTimeout(advance, 4);
    } else {
      if (pass.timer !== undefined) clearTimeout(pass.timer);
      pass.queued = true;
      queueMicrotask(advance);
    }
  }

  /** Download in the background and notify. An optional download leaves the picture as it is
   * when it fails, and later renders request it again per `retryPolicy`. */
  private follow(core: Core, url: string, ticket: number, notify: () => void, optional: boolean): void {
    if (optional && this.postponed(core, url)) return;
    const existing = core.pending.get(url);
    const sub = existing && core.subscriptions?.get(existing);
    if (existing && sub) {
      existing.waiters.set(core, Math.max(existing.waiters.get(core) ?? 0, ticket));
      sub.needed = true;
      return;
    }
    const controller = new AbortController();
    const downloads = new RenderDownloads(controller.signal);
    const waited = this.fetch(core, url, ticket, downloads);
    const entry = core.pending.get(url);
    if (entry) this.watch(core, entry, waited, downloads, { url, needed: true, controller }, url, notify, optional);
    else downloads.close();
  }

  /** `key` names the download among this core's failures. */
  private watch(
    core: Core,
    entry: Download,
    waited: Promise<void>,
    downloads: RenderDownloads,
    subscription: Subscription,
    key: string,
    notify: () => void,
    optional: boolean,
  ): void {
    const subscriptions = core.subscriptions ??= new Map();
    subscriptions.set(entry, subscription);
    const current = () => !this.disposed && !core.retired && subscription.needed && !subscription.controller.signal.aborted;
    const glyphs = !!subscription.glyphFonts || !!this.glyphPattern?.test(key);
    let redraw = true, spaced = false;
    void waited.then(() => {
      core.retries?.delete(key);
      spaced = glyphs;
      if (!glyphs && current()) this.discover(core, key);
    }, error => {
      if (subscription.controller.signal.aborted) {
        redraw = false;
        return;
      }
      redraw = !optional;
      markTrap(this.wasm, error);
      if (this.disposed || core.retired) return;
      if (optional) this.postpone(core, key);
      if (!current()) return;
      if (this.onError) this.onError(error);
      else if (optional) console.error(error);
      else (core.backgroundErrors ??= new Map()).set(key, error);
    }).finally(() => {
      downloads.close();
      if (subscriptions.get(entry) === subscription) subscriptions.delete(entry);
      if (redraw && current()) {
        if (spaced) this.notifyGlyphs(core, notify);
        else notify();
      } else if (core.glyphRedraw !== undefined) this.notifyGlyphs(core, notify);
    });
  }

  /** Space out redraws while more resources are on the way. The last one redraws at once. */
  private notifyGlyphs(core: Core, notify: () => void): void {
    const fire = () => {
      clearTimeout(core.glyphRedraw);
      core.glyphRedraw = undefined;
      if (!this.disposed && !core.retired) notify();
    };
    const wait = (core.drawnAt ?? -Infinity) + GLYPH_REDRAW_MS - performance.now();
    if (wait <= 0 || ![...core.subscriptions!.values()].some(s => s.needed)) fire();
    else core.glyphRedraw ??= setTimeout(fire, wait);
  }

  private detachAll(core: Core): void {
    const subscriptions = core.subscriptions;
    if (!subscriptions?.size) return;
    const reason = new DOMException('Renderer retired.', 'AbortError');
    for (const [entry, sub] of [...subscriptions]) {
      sub.needed = false;
      subscriptions.delete(entry);
      sub.controller.abort(reason);
    }
  }

  private postponed(core: Core, key: string): boolean {
    return this.clock() < (core.retries?.get(key)?.at ?? -Infinity);
  }

  private postpone(core: Core, key: string): void {
    const now = this.clock();
    const retries = core.retries ??= new Map();
    // Forget backoff entries that no render has asked for since; keep manual failures until retryFailed().
    for (const [old, { at }] of retries) if (Number.isFinite(at) && now - at > MAX_RETRY_MS) retries.delete(old);
    const failures = (retries.get(key)?.failures ?? 0) + 1;
    const at = this.retryPolicy === 'manual'
      ? Infinity
      : now + Math.min(MAX_RETRY_MS, 1000 * 2 ** (failures - 1));
    retries.set(key, { failures, at });
  }

  // Share the download, but deliver it once per core with that core's newest ticket.
  // Overlapping renders have separate cores only across a TTL or `OVERLAP_RENDERS` boundary.
  private fetch(core: Core, url: string, ticket: number, downloads?: RenderDownloads, glyphs?: Arrivals): Promise<void> {
    throwIfAborted(downloads?.signal);
    let entry = core.pending.get(url);
    if (entry) {
      join(entry, core, ticket);
    } else {
      const w = this.wasm;
      const controller = new AbortController();
      const waiters = new Map([[core, ticket]]);
      const created: PendingRequest = {
        waiters, controller, liveWaiters: 0, request: Promise.resolve(),
        forget: () => core.pending.get(url) === created && core.pending.delete(url),
      };
      const cached = glyphs?.lookup(url);
      const download = cached ? Promise.resolve(cached) : this.loadResource(url, controller.signal);
      created.request = download.then(async (loaded) => {
        const cancelled = () => controller.signal.aborted || brokenInstances.has(w) || this.disposed;
        // A custom loader may resolve even after its last waiter cancelled.
        if (cancelled()) return;
        const bytes = resourceBytes(loaded, url);
        // A later tile may require more code points from the same range.
        if (created.glyphWaiters) for (const draw of created.glyphWaiters) draw.remember(url, bytes);
        const format = bytes && this.hostImages?.format(bytes);
        const losslessWebp = format === 'image/webp' && isSimpleLosslessWebp(bytes!);
        const urlBytes = encoder.encode(url);
        const wanted = format && withBytes(w, urlBytes, (ptr, len) =>
          [...waiters.keys()].some(target => {
            if (released(target)) return false;
            const kind = w.renderer_wants_pixels?.(target.handle, ptr, len) ?? 0;
            return (kind & 1) !== 0 || (losslessWebp && (kind & 2) !== 0);
          }));
        const image = wanted ? await this.hostImages!.decode(bytes!, format!, controller.signal) : undefined;
        if (cancelled()) return;
        withBytes(w, urlBytes, (urlPtr, urlLen) => {
          const providePart = w.renderer_provide_part;
          if (bytes && bytes.length > PART_BYTES && providePart &&
              new DataView(bytes.buffer, bytes.byteOffset, 4).getUint32(0) === WOFF2_SIGNATURE) {
            // Inspect the response itself. A custom loader may use any URL.
            for (let at = 0; at < bytes.length; at += PART_BYTES) {
              withBytes(w, bytes.subarray(at, at + PART_BYTES), (dataPtr, dataLen) => {
                deliver(w, waiters, handle => providePart(handle, urlPtr, urlLen, dataPtr, dataLen, bytes.length));
              });
            }
            return;
          }
          withBytes(w, bytes ?? new Uint8Array(), (dataPtr, dataLen) => {
            if (image) {
              withBytes(w, image.data, (rgbaPtr, rgbaLen) => {
                deliver(w, waiters, handle => w.renderer_provide_decoded!(handle, urlPtr, urlLen, dataPtr, dataLen,
                  rgbaPtr, rgbaLen, image.width, image.height));
              });
              return;
            }
            deliver(w, waiters, handle => w.renderer_provide(handle, urlPtr, urlLen, dataPtr, dataLen, bytes === null ? 0 : 1));
          });
        });
        this.reportFailures(waiters.keys());
      }).finally(created.forget);
      // A later loader can throw synchronously before Promise.all attaches.
      created.request.catch(() => {});
      core.pending.set(url, created);
      entry = created;
    }
    if (glyphs) (entry.glyphWaiters ??= new Set()).add(glyphs);
    return waitFor(entry, downloads);
  }

  /** Tell the host about unreadable resources, once for all cores that were given the same one. */
  private reportFailures(cores: Iterable<Core>): void {
    const { onResourceError, wasm: w } = this;
    if (!onResourceError || !w.renderer_take_failures) return;
    const failures = new Map<string, ResourceFailure>();
    for (const core of cores) {
      if (released(core) || !w.renderer_take_failures(core.handle)) continue;
      for (const failure of JSON.parse(outputText(w)) as ResourceFailure[]) failures.set(failure.message, failure);
    }
    for (const failure of failures.values()) onResourceError(failure);
  }

  // Needs no I/O, so it happens as soon as a tile brings new text, often while other tiles are loading.
  private drawIdeographs(core: Core, { font: css, glyphs: store }: { font: IdeographFont; glyphs: Ideographs }): void {
    const w = this.wasm;
    const count = w.renderer_local_glyph_needs!(core.handle);
    if (!count) return;
    for (const { font, codepoints } of readGlyphNeeds(w, count)) {
      const glyphs = store.draw(font, css, codepoints);
      withText(w, font, (fontPtr, fontLen) => withBytes(w, glyphs, (ptr, len) => {
        if (!w.renderer_provide_local_glyphs!(core.handle, fontPtr, fontLen, ptr, len)) throw new Error('Invalid local glyphs');
      }));
    }
  }

  private followGlyphs(
    core: Core,
    requests: GlyphRequest[],
    ticket: number,
    notify: () => void,
    optional: boolean,
  ): void {
    const fonts = requests.map(r => r.font);
    const key = `glyphs:${fonts.join('\0')}`;
    if (optional && this.postponed(core, key)) return;
    for (const batch of this.acquireGlyphBatches(core, requests)) {
      const existing = core.subscriptions?.get(batch);
      if (existing) {
        batch.waiters.set(core, Math.max(batch.waiters.get(core) ?? 0, ticket));
        existing.needed = true;
        continue;
      }
      const controller = new AbortController();
      const downloads = new RenderDownloads(controller.signal);
      join(batch, core, ticket);
      const waited = waitFor(batch, downloads);
      this.watch(core, batch, waited, downloads, { glyphFonts: fonts, needed: true, controller }, key, notify, optional);
    }
  }

  // Deduplicate in-flight code points across overlapping renders, delivering each batch with the
  // exact code points it requested so concurrent renders cannot lose or misattribute glyphs.
  private fetchGlyphBatches(core: Core, requests: GlyphRequest[], ticket: number, downloads?: RenderDownloads): Promise<void>[] {
    throwIfAborted(downloads?.signal);
    const batches = this.acquireGlyphBatches(core, requests);
    for (const batch of batches) join(batch, core, ticket);
    return batches.map(batch => waitFor(batch, downloads));
  }

  private acquireGlyphBatches(core: Core, requests: GlyphRequest[]): PendingGlyphBatch[] {
    const matched = new Set<PendingGlyphBatch>();
    const remaining: GlyphRequest[] = [];
    for (const req of requests) {
      const missing: number[] = [];
      for (const cp of req.codepoints) {
        let coveredBy: PendingGlyphBatch | undefined;
        for (const batch of core.pendingGlyphs) {
          if (batch.covered.get(req.font)?.has(cp)) {
            coveredBy = batch;
            break;
          }
        }
        if (coveredBy) matched.add(coveredBy);
        else missing.push(cp);
      }
      if (missing.length) remaining.push({ font: req.font, codepoints: missing });
    }
    const batches: PendingGlyphBatch[] = [...matched];
    if (remaining.length) {
      const w = this.wasm;
      const controller = new AbortController();
      const waiters = new Map<Core, number>();
      const covered = new Map(remaining.map(r => [r.font, new Set(r.codepoints)]));
      // Pass fresh copies so a loader mutating its arguments cannot corrupt our record.
      const snapshot = remaining.map(r => ({ font: r.font, codepoints: [...r.codepoints] }));
      const created: PendingGlyphBatch = {
        requests: remaining,
        covered,
        waiters,
        controller,
        liveWaiters: 0,
        forget: () => core.pendingGlyphs.delete(created),
        request: Promise.resolve(),
      };
      created.request = this.loadGlyphs!(snapshot, controller.signal).then((responses) => {
        if (controller.signal.aborted || brokenInstances.has(w) || this.disposed) return;
        if (!Array.isArray(responses) || responses.length !== remaining.length) {
          throw new TypeError(`loadGlyphs must return an array of length ${remaining.length}`);
        }
        for (let i = 0; i < responses.length; i++) {
          const item = responses[i];
          if (item !== null && !(item instanceof Uint8Array)) {
            throw new TypeError(`loadGlyphs response at index ${i} must be Uint8Array or null`);
          }
        }
        for (let i = 0; i < remaining.length; i++) {
          const { font, codepoints } = remaining[i]!;
          const bytes = responses[i]!;
          const fontBytes = encoder.encode(font);
          const cpBytes = packCodepoints(codepoints);
          withBytes(w, fontBytes, (fontPtr, fontLen) =>
            withBytes(w, cpBytes, (cpsPtr, cpsLen) =>
              withBytes(w, bytes ?? new Uint8Array(), (dataPtr, dataLen) => {
                deliver(w, waiters, handle => w.renderer_provide_glyphs!(
                  handle, fontPtr, fontLen, cpsPtr, cpsLen, dataPtr, dataLen, bytes === null ? 0 : 1));
              }),
            ),
          );
        }
      }).finally(created.forget);
      core.pendingGlyphs.add(created);
      batches.push(created);
    }
    return batches;
  }

  private createCore(
    args: ViewArgs, pending: Requests, pendingGlyphs: GlyphRequests, create = this.wasm.renderer_new,
  ): Core {
    const style = this.style;
    const w = this.wasm;
    const scope = this.shared?.acquire(w, this.clock());
    let handle: number;
    if (style instanceof Uint8Array) {
      handle = withBytes(w, style, (ptr, len) => create(ptr, len, ...args));
    } else {
      // A local font table belongs to just this renderer. Composed overlays
      // that could not be replayed as edits must also stay out of shared storage.
      const reusable = this.reuseStyle && !this.snapshot.composed && !(scope && isLocalStyle(style));
      const cached = reusable ? cachedStyle(w, style, this.snapshot.baseLayerCount, scope?.styles) : undefined;
      const id = cached ?? compileHandle(this.wasm, style);
      // A normal failure returns zero. On a trap the whole instance is discarded
      // and even freeing a temporary handle would call into a broken allocator.
      handle = this.wasm.renderer_from_style(id, ...args);
      if (cached === undefined) this.wasm.style_free(id);
    }
    check(this.wasm, handle);
    if (this.queryable) this.wasm.renderer_enable_feature_queries(handle);
    if (this.ttlMs === 0 || this.tiles !== 'lru') this.wasm.renderer_set_keep_buckets(handle, 0);
    if (this.loadGlyphs) w.renderer_set_external_glyphs!(handle, 1);
    if (this.ideographs) w.renderer_set_local_ideographs!(handle, 1);
    if (scope?.glyphs) w.renderer_set_glyph_cache(handle, scope.glyphs);
    if (scope?.sprites && this.reuseSprites) w.renderer_set_sprite_cache(handle, scope.sprites);
    try {
      const editsJson = this.snapshot.replay;
      if (editsJson) check(w, withText(w, editsJson, (ptr, len) => w.renderer_apply_layer_edits(handle, ptr, len)));
      const core: Core = {
        handle, createdAt: this.clock(), active: 0, hasExportSource: false, retired: false,
        uses: 0, pending, pendingGlyphs, lastGlobalState: null,
      };
      if (this.images) this.writeImages(core, this.images);
      return core;
    } catch (error) {
      if (!brokenInstances.has(this.wasm)) this.wasm.renderer_free(handle);
      throw error;
    }
  }

  /** Whether renders keep an expired core and update its resources in the background. */
  private get revalidates(): boolean {
    return this.ttlMs > 0 && !!(this.onArrival ?? this.onInvalidate);
  }

  private expired(core: Core): boolean {
    return this.clock() - core.createdAt >= this.ttlMs;
  }

  /** Whether the next render needs a new core. */
  private outdated(core: Core): boolean {
    if (this.ttlMs === 0) return core.uses >= OVERLAP_RENDERS;
    return !this.revalidates && this.expired(core);
  }

  /** The current core if it can be edited in place: later renders use it and none does now. */
  private idleCore(): Core | undefined {
    const { core } = this;
    return core && !core.retired && core.active === 0 && !this.outdated(core) ? core : undefined;
  }

  /** Give the next render a new core. The current one is freed after its last render. */
  private retire(): void {
    const { core } = this;
    if (!core) return;
    core.retired = true;
    this.detachAll(core);
    if (released(core)) {
      core.pixelBuffer = undefined;
      core.pixelWidth = undefined;
      if (!brokenInstances.has(this.wasm)) this.wasm.renderer_free(core.handle);
    }
    this.core = undefined;
  }

  /**
   * The current WASM renderer, replaced once older than the cache TTL. A host that takes
   * notifications keeps it, with its transitions, and replaces the resources instead. With a TTL of 0, renders
   * that overlap share one (up to `OVERLAP_RENDERS`), freed when the last of them ends.
   */
  private acquire(args: ViewArgs): Core {
    this.assertUsable();
    this.shared?.assertOpen();
    if (this.core && this.revalidates && this.expired(this.core)) {
      this.wasm.renderer_expire(this.core.handle);
      this.core.createdAt = this.clock();
    }
    if (this.core && this.outdated(this.core)) this.retire();
    let core = this.core;
    if (!core) {
      // Expiring a positive TTL starts a new generation of requests. Zero-TTL
      // batches may still share downloads with an earlier, active batch.
      core = this.createCore(
        args,
        this.ttlMs === 0 ? this.pending : new Map(),
        this.ttlMs === 0 ? this.pendingGlyphs : new Set(),
      );
      this.core = core;
    }
    core.active++;
    core.uses++;
    return core;
  }

  private release(core: Core) {
    core.active--;
    if (core.active !== 0) return;
    if (core.sharingViews) {
      this.wasm.renderer_reuse_projected_views!(core.handle, 0);
      core.sharingViews = false;
    }
    if (this.ttlMs === 0 && !core.retired) {
      core.retired = true;
      if (this.core === core) this.core = undefined;
    }
    if (core.retired) {
      core.pixelBuffer = undefined;
      core.pixelWidth = undefined;
      this.wasm.renderer_free(core.handle);
    } else if (this.tiles !== 'lru') {
      this.wasm.renderer_trim_tiles(core.handle, this.tiles === 'parent' ? 1 : 0);
    }
  }
}
