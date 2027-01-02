import type { GpuPainter } from './gpu-painter.ts';
import {
  type Backend, type CameraMath, type CoreBox, type CoreState, type CoreView,
  type FeatureIndex, type FrameOptions, type ImageFormat, pixelSize, type RenderResult, type ScreenCamera, interruptedFrame,
  type StyleSnapshot, throwIfAborted, type TileRetention,
} from './api.ts';
import { projectedCamera } from './camera.ts';
import { Arrivals, glyphPattern, overlapsByDefault } from './arrivals.ts';
import { RenderDownloads } from './downloads.ts';
import { invalidateBatches, syncBatches } from './projected-batches.ts';
import { forgetFeatureState, syncFeatureState } from './feature-state.ts';
import { clearUpdate, getUpdateToken, patchPixelBuffer, readUpdate, recordUpdate } from './frame-update.ts';
import { HostImages } from './host-images.ts';
import type { IdeographFont, Ideographs } from './ideographs.ts';
import { equalBytes, syncImages, type ImageSet } from './images.ts';
import type { GlyphLoader, InitOptions, RetryPolicy } from './index.ts';
import type { WasmCache } from './shared-cache.ts';
import type { StyleEdit } from './snapshot.ts';
import {
  assertDrawable, cachedStyle, compileHandle, discardInstance, isCompiledStyleRef, isLocalStyle,
  OVERLAP_RENDERS, panView, type PixelPan, projections, readGlyphNeeds,
  screenCamera, type StyleInput, styles, takeFeatureIndex, wasmCoordinates, type ViewArgs, viewArgs, type WasmExports,
} from './wasm-bridge.ts';
import {
  brokenInstances, check, encoder, piecesOutput, markTrap, numericOutput, outputText, withBytes, withOutput, withText,
} from './wasm-memory.ts';
import { type Core, type GlyphRequests, released, type Requests, WasmResourceLoader } from './wasm-resources.ts';

function encodePixels(w: WasmExports, ptr: number, len: number, width: number, height: number, format: ImageFormat) {
  if (format === 'png') return w.encode_png(ptr, len, width, height);
  if (format === 'webp') {
    if (!w.encode_webp) throw new Error('This WASM build does not support WebP encoding');
    return w.encode_webp(ptr, len, width, height);
  }
  if ('webp' in format) {
    if (!w.encode_webp_lossy) throw new Error('This WASM build does not support lossy WebP encoding');
    return w.encode_webp_lossy(ptr, len, width, height, format.webp);
  }
  if (!w.encode_jpeg) throw new Error('This WASM build does not support JPEG encoding');
  return w.encode_jpeg(ptr, len, width, height, format.jpeg);
}

/** The quality of formats that can be written while the map is drawn. PNG has none, which the core takes as above 100. */
function stillQuality(format: ImageFormat): number | undefined {
  if (format === 'png') return 101;
  return typeof format === 'object' && 'webp' in format ? format.webp : undefined;
}

/** Returns the status of a draw, `encoded` if the output is a file, or `painted` / `needsCpu` if its picture is not in
 * the output. */
type Finish = (handle: number, oldest: number, core: object) => number | typeof painted | typeof encoded | typeof needsCpu;
const painted = Symbol('painted');
const encoded = Symbol('encoded');
const needsCpu = Symbol('needs CPU');

/** What a backend is created with. None of it changes afterwards. */
export interface BackendSettings {
  module: WebAssembly.Module | undefined;
  instance: Promise<WasmExports>;
  loadResource: NonNullable<InitOptions['loadResource']>;
  loadGlyphs?: GlyphLoader;
  /** Unset: see `overlapsByDefault`. */
  overlapGlyphs: boolean | undefined;
  ideographs?: { font: IdeographFont; glyphs: Ideographs };
  glJsBreaks: boolean;
  hostImages?: HostImages;
  ttlMs: number;
  tiles: TileRetention;
  clock: () => number;
  shared?: WasmCache;
  reuseStyle: boolean;
  reuseSprites: boolean;
  fadeDuration: number;
  queryable: boolean;
  reusePixelBuffer: boolean;
  onInvalidate?: () => void;
  onError?: (error: unknown) => void;
  onResourceError?: InitOptions['onResourceError'];
  retryPolicy: RetryPolicy;
  /** Set for a session. A failed download then neither asks for a redraw nor fails one. */
  onArrival?: () => void;
  /** Draws with WebGPU if it can, or says why not. */
  painter?: GpuPainter | string;
  /** Independent images never edit layers. Their styles skip what only edits need. */
  fixed: boolean;
  /** Lazily created CPU fallback backend when this Wasm module has no CPU rasterizer. */
  cpuFallback?: () => Promise<WasmBackend>;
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
  private lastTicket = 0;
  isFading = false;
  isLoading = false;
  private readonly settings: BackendSettings;
  private readonly wasm: WasmExports;
  private readonly coordinates: ReturnType<typeof wasmCoordinates>;
  private readonly resources: WasmResourceLoader;
  /** JSON, its bytes, an isolated snapshot including host glyphs, or a caller-owned compiled style. */
  private style: StyleInput;
  /** Latest full style JSON for syncing a lazily loaded CPU fallback backend. */
  private styleJson?: string;
  private glyphPattern?: RegExp;
  private images?: ImageSet;
  /** Lazily initialized CPU backend for GPU-only Wasm builds. */
  private cpuPromise?: Promise<WasmBackend>;
  private cpuBackend?: WasmBackend;
  private cpuStyleSync = false;
  private cpuImagesSync = false;
  snapshot: StyleSnapshot;
  readonly sourceFilters?: string;

  constructor(
    settings: BackendSettings,
    wasm: WasmExports,
    style: StyleInput,
    snapshot: StyleSnapshot,
    sourceFilters?: string,
    styleJson?: string,
  ) {
    this.settings = settings;
    this.wasm = wasm;
    this.coordinates = wasmCoordinates(wasm);
    this.style = style;
    this.styleJson = styleJson;
    this.snapshot = snapshot;
    this.sourceFilters = sourceFilters;
    if (!settings.loadGlyphs) this.glyphPattern = glyphPattern(snapshot.glyphs);
    this.resources = new WasmResourceLoader(
      wasm,
      settings,
      () => this.disposed,
      () => this.glyphPattern,
      url => this.snapshot.isTileDocument(url),
      error => this.noteCrash(error),
    );
  }

  private get hasCpu(): boolean {
    return !!this.wasm.renderer_render;
  }

  /** Replace the style and replay any recorded snapshot edits onto a lazily created or resynced backend. */
  syncFromSnapshot(json: string, snapshot: StyleSnapshot): void {
    this.setStyle(json, snapshot);
    const replay = snapshot.replay;
    if (replay) {
      this.guardWasm(() => {
        const w = this.wasm;
        const live = this.idleCore();
        if (live) check(w, withText(w, replay, (ptr, len) => w.renderer_apply_layer_edits(live.handle, ptr, len)));
      });
    }
  }

  private async ensureCpu(): Promise<WasmBackend> {
    if (!this.settings.cpuFallback) {
      throw new Error('This WASM build has no CPU renderer');
    }
    this.cpuPromise ??= this.settings.cpuFallback().then(backend => {
      if (this.disposed) {
        backend.dispose();
        throw new Error('Renderer has been disposed');
      }
      this.cpuBackend = backend;
      this.cpuStyleSync = false;
      this.cpuImagesSync = !this.images;
      return backend;
    }, error => {
      this.cpuPromise = undefined;
      throw error;
    });
    const cpu = await this.cpuPromise;
    if (this.disposed) throw new Error('Renderer has been disposed');
    if (!this.cpuStyleSync) {
      // Compiled styles keep their prepared input as bytes. Decode only if the CPU fallback is used.
      const input = isCompiledStyleRef(this.style) ? this.style.input : this.style;
      this.styleJson ??= typeof input === 'string' ? input : isLocalStyle(input) ? input.json : new TextDecoder().decode(input);
      cpu.syncFromSnapshot(this.styleJson, this.snapshot);
      this.cpuStyleSync = true;
    }
    if (!this.cpuImagesSync) {
      cpu.setImages(this.images);
      this.cpuImagesSync = true;
    }
    return cpu;
  }

  /** Use the same tile, sprite and glyph pipeline for the browser demo's GPU command stream. */
  async gpuFrame(view: CoreView | CoreBox, signal: AbortSignal) {
    const draw = this.wasm.renderer_gpu_frame_ms;
    if (!draw) throw new Error('This Wasm build has no WebGPU prototype');
    const pitch = 'projjson' in view ? 0 : view.pitch ?? 0;
    let bytes = new Uint8Array();
    await this.run(view, new Uint8Array(), undefined, signal,
      loading => { this.isLoading = loading; },
      (handle, oldest) => {
        const ok = draw(handle, pitch, oldest, performance.now(), this.settings.fadeDuration);
        if (ok) bytes = piecesOutput(this.wasm);
        return ok;
      });
    return { bytes, loading: this.isLoading };
  }

  async renderEncoded(view: CoreView | CoreBox, format: ImageFormat, state: CoreState, signal?: AbortSignal) {
    return (await this.render(view, state, signal, undefined, format)).bytes;
  }

  async render(view: CoreView | CoreBox, state?: CoreState, signal?: AbortSignal, frame?: FrameOptions, format?: ImageFormat): Promise<RenderResult> {
    const nowMs = frame?.nowMs;
    const { painter } = this.settings;
    const gpu = !format && !view.tiled && typeof painter === 'object' ? painter : undefined;
    let fallback = typeof painter === 'string' ? painter : painter && frame?.software;
    // When this Wasm module has no CPU rasterizer, delegate straight to the lazily loaded CPU module.
    if (!this.hasCpu && (!gpu || fallback)) {
      const cpu = await this.ensureCpu();
      const result = await cpu.render(view, state, signal, frame, format);
      this.isLoading = cpu.isLoading;
      this.isFading = cpu.isFading;
      return fallback !== undefined ? { ...result, fallback } : result;
    }
    let bitmap: ImageBitmap | undefined;
    // A GPU draws the exact center as fast as a center on whole pixels.
    if ((!gpu || fallback) && frame?.panOrigin && this.wasm.renderer_screen_center && this.wasm.renderer_set_pixel_pan && !('projjson' in view)) {
      view = panView(view, frame.panOrigin);
    }
    let attributions: RenderResult['attributions'] = [];
    let camera: ScreenCamera | undefined;
    let index: FeatureIndex | undefined;
    const { wasm, coordinates, settings: { queryable } } = this;
    let fading = false;
    let loading = false;
    let deferredToCpu = false;
    const bytes = await this.run(
      view,
      new Uint8Array(),
      state ?? { globalState: null, featureState: null },
      signal,
      (isLoading) => {
        loading = isLoading;
        this.isLoading = isLoading;
      },
      (handle, oldest, core) => {
        // Read metadata before render replaces the shared output buffer with RGBA.
        if (!format && this.wasm.renderer_attributions) {
          const len = this.wasm.renderer_attributions(handle);
          attributions = len === 0 ? [] : JSON.parse(outputText(this.wasm));
        }
        const { onInvalidate, fadeDuration } = this.settings;
        let result: number;
        if (gpu && !fallback) {
          const { width, height } = pixelSize(view);
          const picture = gpu.paint(core, width, height, () => this.wasm.renderer_gpu_reset!(handle), () => {
            check(this.wasm, this.wasm.renderer_gpu_frame_ms!(handle, 0, oldest, nowMs ?? performance.now(), fadeDuration));
            return piecesOutput(this.wasm);
          });
          if ('bitmap' in picture) {
            ({ bitmap, pending: fading } = picture);
            this.isFading = fading;
            describe();
            return painted;
          }
          fallback = picture.refused;
        }
        if (!this.wasm.renderer_render) {
          deferredToCpu = true;
          return needsCpu;
        }
        if (view.tiled || (!onInvalidate && !fadeDuration && nowMs === undefined)) {
          const quality = format && stillQuality(format);
          if (quality !== undefined && this.wasm.renderer_render_still) {
            const status = this.wasm.renderer_render_still(handle, oldest, quality);
            return status === 1 ? encoded : status;
          }
          result = this.wasm.renderer_render(handle, oldest);
        } else if (frame?.interrupt && onInvalidate && this.wasm.renderInterruptible) {
          result = this.wasm.renderInterruptible(frame.interrupt, handle, oldest, nowMs ?? performance.now(), fadeDuration);
          if (result === 3) throw interruptedFrame;
        } else {
          result = this.wasm.renderer_render_frame_ms?.(handle, oldest, nowMs ?? performance.now(), fadeDuration)
            ?? this.wasm.renderer_render_frame!(handle, oldest, fadeDuration ? (nowMs ?? performance.now()) / fadeDuration : NaN);
        }
        fading = result === 2;
        this.isFading = fading;
        if (result) describe();
        return result;

        function describe() {
          if (frame) camera = 'projjson' in view ? projectedCamera(view, coordinates) : screenCamera(wasm, handle, view);
          if (queryable) index = takeFeatureIndex(wasm, handle);
        }
      },
      format,
    );
    if (deferredToCpu) {
      const cpu = await this.ensureCpu();
      const result = await cpu.render(view, state, signal, frame, format);
      this.isLoading = cpu.isLoading;
      this.isFading = cpu.isFading;
      return fallback !== undefined ? { ...result, fallback } : result;
    }
    return { bytes, isLoading: loading, isFading: fading, camera, index, attributions, bitmap, fallback };
  }

  exportTile(box: CoreBox, source: string, signal?: AbortSignal): Promise<Uint8Array<ArrayBuffer>> {
    if (!this.wasm.renderer_export_tile) throw new Error('This WASM build does not support tile export');
    return this.run(box, encoder.encode(source), undefined, signal, undefined, this.wasm.renderer_export_tile);
  }

  // Encoding needs no renderer. A frame can outlive the one that drew it.
  async encode(rgba: Uint8Array<ArrayBuffer>, width: number, height: number, format: ImageFormat): Promise<Uint8Array<ArrayBuffer>> {
    if (format !== 'png' && !this.wasm.encode_webp && this.settings.cpuFallback) {
      return (await this.ensureCpu()).encode(rgba, width, height, format);
    }
    return this.guardInstance(() => {
      const w = this.wasm;
      const run = (ptr: number, len: number) => encodePixels(w, ptr, len, width, height, format);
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

  forward(projjson: string, lng: number, lat: number): [x: number, y: number] {
    return this.guardWasm(() => this.coordinates.forward(projjson, lng, lat));
  }

  inverse(projjson: string, x: number, y: number): [lng: number, lat: number] | null {
    return this.guardWasm(() => this.coordinates.inverse(projjson, x, y));
  }

  validateOverlay(json: string): void {
    this.validate('validate_overlay', json);
  }

  initializeValidated(): boolean {
    const create = this.wasm.renderer_new_checked;
    if (!create || this.core || !this.settings.ttlMs || this.sourceFilters || !(this.style instanceof Uint8Array)) return false;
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
        invalidateBatches(live);
        this.resources.refreshNotifications(live);
      }
      this.releaseGlyphStyle();
      this.style = this.settings.reuseStyle && next instanceof Uint8Array ? json : next;
      this.styleJson = json;
      this.snapshot = snapshot;
      this.cpuStyleSync = false;
      if (!this.settings.loadGlyphs) this.glyphPattern = glyphPattern(snapshot.glyphs);
    });
  }

  editLayers(json: string, captured: readonly StyleEdit[]): void {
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
          if (this.settings.ttlMs > 0 && !this.core) {
            this.core = core;
            keep = true;
          } else {
            this.retire();
          }
        } finally {
          if (!keep && !brokenInstances.has(w)) w.renderer_free(handle);
        }
      }
      this.snapshot.record(captured);
      this.cpuStyleSync = false;
      if (live) {
        // A deleted generation loses its selection even if the next draw
        // presents exactly the same snapshot of feature state.
        if (captured.some(e => e.type === 'remove-source')) forgetFeatureState(live);
        invalidateBatches(live, captured);
        this.resources.refreshNotifications(live, captured);
      }
    });
  }

  prepare(): void {
    this.guardWasm(() => {
      if (this.idleCore()) return;
      const core = this.createCore([0, 0, 0, 0, 256, 256, 1, 0, 0], new Map(), new Set());
      let keep = false;
      try {
        if (this.settings.ttlMs > 0 && !this.core) {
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
        if (this.cpuBackend) this.cpuBackend.setImages(images);
        else this.cpuImagesSync = false;
        this.resources.refreshNotifications(core);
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

  pauseDiscovery(): void {
    this.resources.pauseDiscovery();
    this.cpuBackend?.pauseDiscovery();
  }

  retryFailed(): boolean {
    let retried = false;
    if (!this.disposed && this.core && !this.core.retired) {
      retried = this.resources.retryFailed(this.core);
    }
    if (this.cpuBackend?.retryFailed()) retried = true;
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
    this.pauseDiscovery();
    this.disposed = true;
    this.cpuBackend?.dispose();
    this.cpuBackend = undefined;
    this.cpuPromise = undefined;
    const projection = projections.get(this.wasm);
    if (projection) {
      projections.delete(this.wasm);
      if (!brokenInstances.has(this.wasm)) this.wasm.projection_free(projection.handle);
    }
    this.releaseGlyphStyle();
    this.style = '';
    const abort = new DOMException('Renderer has been disposed.', 'AbortError');
    if (this.core) {
      this.resources.abortPending(this.core.pending, this.core.pendingGlyphs, abort);
      this.retire();
    }
    this.resources.abortPending(this.pending, this.pendingGlyphs, abort);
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
    discardInstance(this.settings.module, this.settings.instance, this.wasm);
  }

  private assertUsable() {
    if (this.disposed) {
      throw new Error('Renderer has been disposed');
    }
    this.assertInstance();
  }

  get crashed(): boolean {
    return !!this.broken || brokenInstances.has(this.wasm) || !!this.cpuBackend?.crashed;
  }

  private assertInstance() {
    if (this.crashed) {
      throw new Error('The renderer crashed earlier; create a new one', { cause: this.broken ?? this.cpuBackend?.broken });
    }
  }

  /** Point a core at `view`. */
  private setView(handle: number, view: (CoreView & { pan?: PixelPan }) | CoreBox, projjsonBytes?: Uint8Array) {
    const w = this.wasm;
    const pitch = 'projjson' in view ? 0 : view.pitch ?? 0;
    if (w.renderer_set_pitch) check(w, w.renderer_set_pitch(handle, pitch));
    else if (pitch) throw new Error('This Wasm module does not support pitch');
    const roll = 'projjson' in view ? 0 : view.roll ?? 0;
    if (w.renderer_set_roll) check(w, w.renderer_set_roll(handle, roll));
    else if (roll) throw new Error('This Wasm module does not support roll');
    if (!('projjson' in view)) {
      const ok = view.pan && w.renderer_set_pixel_pan
        ? w.renderer_set_pixel_pan(handle, view.lng, view.lat, view.zoom, view.width, view.height,
          view.pixelRatio, ...view.pan.origin, view.pan.dx, view.pan.dy)
        : w.renderer_set_view(handle, ...viewArgs(view));
      // Older modules did not return a status for Mercator updates.
      if (ok === 0) check(w, ok);
      return;
    }
    const { bbox, bearing, width, height, pixelRatio, margin, tiled } = view;
    // The PROJJSON must not land in the memory of the last picture, which the next one can use.
    w.renderer_claim_output?.(handle, width, height, pixelRatio);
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
    finish: Finish,
    format?: ImageFormat,
  ): Promise<Uint8Array<ArrayBuffer>> {
    try {
      return await this.runOnce(view, source, state, signal, onLoading, finish, format);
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
    finish: Finish,
    format?: ImageFormat,
  ): Promise<Uint8Array<ArrayBuffer>> {
    throwIfAborted(signal);
    assertDrawable(view);
    const w = this.wasm;
    const core = this.acquire(viewArgs(view));
    const ticket = ++this.lastTicket;
    core.tickets.add(ticket);
    let arrivals: Arrivals | undefined;
    let downloads: RenderDownloads | undefined;
    let prepared = false;
    let released = false;
    try {
      const notify = !view.tiled && !source.length ? this.settings.onInvalidate : undefined;
      this.pauseDiscovery();
      if (notify && core.backgroundErrors?.size) {
        // Report the first failure as before, after any style change has
        // filtered out failures for URLs that are no longer needed.
        const error = core.backgroundErrors.values().next().value;
        core.backgroundErrors.clear();
        throw error;
      }
      const overlap = !notify && !source.length && (this.settings.overlapGlyphs ?? overlapsByDefault(view)) && (this.settings.loadGlyphs || this.glyphPattern);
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
        syncBatches(core, state?.projectedBatches, json => {
          if (!w.renderer_batch) throw new Error('This Wasm module does not support projected batches');
          check(w, withText(w, json, (ptr, len) => w.renderer_batch!(core.handle, ptr, len)));
          return withOutput(w, bytes => new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0, true));
        });
        if (state !== undefined) this.setState(core, state);
        if (source.length > 0 || core.hasExportSource) {
          if (!w.renderer_set_export_source) throw new Error('This WASM build does not support tile export');
          check(w, withBytes(w, source, (ptr, len) => w.renderer_set_export_source!(core.handle, ptr, len)));
          core.hasExportSource = source.length > 0;
        }
        w.renderer_set_ticket(core.handle, ticket);
        if (this.settings.ideographs && !source.length) this.resources.drawIdeographs(core, this.settings.ideographs);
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
          (overlap && urls.length > 0 && this.settings.loadGlyphs && w.renderer_labels_pending!(core.handle));
        const glyphCount = this.settings.loadGlyphs && !wait ? w.renderer_glyph_needs!(core.handle) : 0;
        const glyphRequests = glyphCount ? readGlyphNeeds(w, glyphCount) : [];
        const total = urls.length + glyphRequests.length;
        if (!source.length) onLoading?.(!!notify && total > 0);
        if (total === 0 && !arrivals?.loadingGlyphs) break;
        if (notify) {
          for (const url of urls) this.resources.follow(core, url, ticket, notify, !!this.settings.onArrival);
          if (glyphRequests.length) this.resources.followGlyphs(core, glyphRequests, ticket, notify, !!this.settings.onArrival);
          break;
        }
        // A glyph request may join multiple batches. Early arrivals span rounds.
        if (signal || urls.length > 1 || glyphRequests.length) downloads ??= new RenderDownloads(signal);
        let loading: Promise<unknown>;
        if (overlap && (arrivals || (urls.length > 0 && total > 1))) {
          arrivals ??= new Arrivals((this.settings.ttlMs === 0 ? 1 : 32) * 1024 * 1024,
            url => this.snapshot.isTileDocument(url));
          loading = arrivals.wait(urls, this.glyphPattern,
            (url, cache) => this.resources.fetch(core, url, ticket, downloads, cache),
            glyphRequests.length ? () => this.resources.fetchGlyphBatches(core, glyphRequests, ticket, downloads) : undefined);
        } else {
          if (round >= 32) throw new Error('Resource requests did not settle');
          const pending = urls.map((url) => this.resources.fetch(core, url, ticket, downloads));
          if (glyphRequests.length) pending.push(...this.resources.fetchGlyphBatches(core, glyphRequests, ticket, downloads));
          loading = Promise.all(pending);
        }
        // Give cache hits a chance to finish. Only start CPU work after the loader has
        // started, and never paint a core another draw may have moved in the meantime.
        // The URL check avoids timers for unrelated loads. The core verifies dependencies
        // again before painting, including URLs shared by a glyph range and a source.
        if (overlap && view.tiled && !prepared && core.active === 1 && w.renderer_prepare_base &&
            (this.settings.ttlMs === 0 ? core.uses === 1 : w.renderer_discard_base) &&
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
      const arrived = this.settings.onArrival ?? this.settings.onInvalidate;
      if (arrived && !view.tiled && !source.length && w.renderer_stale(core.handle)) {
        for (const url of outputText(w).split('\n')) this.resources.follow(core, url, ticket, arrived, true);
      }
      // Tickets increase, so the first in the set is the oldest in progress.
      const oldest = core.tickets.values().next().value!;
      // Link successive outputs in actual draw order, even if a caller drops a frame.
      const previous = core.previousOutput;
      core.previousOutput = undefined;
      const status = finish(core.handle, oldest, core);
      if (status === needsCpu) return new Uint8Array();
      if (status === encoded) return piecesOutput(w);
      check(w, status);
      if (notify) {
        this.resources.markDrawn(core, ticket, this.isLoading);
      }
      if (status === painted) return new Uint8Array();
      if (format) {
        // OUT owns the pixels. Reclaim tiles before allocating encoder scratch
        // space, but only if this is the last draw of a disposable renderer.
        if (w.renderer_free_keep_output && this.settings.ttlMs === 0 && core.active === 1) {
          this.release(core, w.renderer_free_keep_output);
          released = true;
        }
        const { width, height } = pixelSize(view);
        check(w, encodePixels(w, w.out_ptr(), w.out_len(), width, height, format));
        return withOutput(w, bytes => bytes.slice());
      }
      const update = !view.tiled && !source.length && w.out_update?.();
      const width = Math.round(view.width * view.pixelRatio);
      return withOutput(w, bytes => {
        const raw = update ? readUpdate(w.memory.buffer, update) : undefined;
        let out: Uint8Array<ArrayBuffer>;
        if (this.settings.reusePixelBuffer && !source.length) {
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
      if (prepared && !released && !brokenInstances.has(w)) w.renderer_discard_base?.(core.handle, ticket);
      downloads?.cancel(error);
      throw error;
    } finally {
      downloads?.close();
      core.tickets.delete(ticket);
      if (!released && !brokenInstances.has(w)) {
        // Draws still in progress need not keep this one's tiles.
        w.renderer_end_ticket(core.handle, ticket);
        this.release(core);
      }
    }
  }

  private createCore(
    args: ViewArgs, pending: Requests, pendingGlyphs: GlyphRequests, create = this.wasm.renderer_new,
  ): Core {
    const style = this.style;
    const w = this.wasm;
    const scope = this.settings.shared?.acquire(w, this.settings.clock());
    let handle: number;
    if (isCompiledStyleRef(style)) {
      if (style.disposed) throw new Error('CompiledStyle has been disposed');
      if (this.wasm === style.wasm && !brokenInstances.has(style.wasm)) {
        handle = this.wasm.renderer_from_style(style.handle, ...args);
      } else {
        const id = compileHandle(this.wasm, style.input, true);
        handle = this.wasm.renderer_from_style(id, ...args);
        if (!brokenInstances.has(this.wasm)) this.wasm.style_free(id);
      }
    } else if (style instanceof Uint8Array) {
      handle = withBytes(w, style, (ptr, len) => create(ptr, len, ...args, +this.settings.fixed));
    } else {
      // A local font table belongs to just this renderer. Composed overlays
      // that could not be replayed as edits must also stay out of shared storage.
      const reusable = this.settings.reuseStyle && !this.snapshot.composed && !(scope && isLocalStyle(style));
      const cached = reusable ? cachedStyle(w, style, this.snapshot.baseLayerCount, scope?.styles, this.settings.fixed) : undefined;
      const id = cached ?? compileHandle(this.wasm, style, this.settings.fixed);
      // A normal failure returns zero. On a trap the whole instance is discarded
      // and even freeing a temporary handle would call into a broken allocator.
      handle = this.wasm.renderer_from_style(id, ...args);
      if (cached === undefined) this.wasm.style_free(id);
    }
    check(this.wasm, handle);
    if (this.settings.queryable) this.wasm.renderer_enable_feature_queries(handle);
    if (this.settings.ttlMs === 0 || this.settings.tiles !== 'lru') this.wasm.renderer_set_keep_buckets(handle, 0);
    if (this.settings.loadGlyphs) w.renderer_set_external_glyphs!(handle, 1);
    if (this.settings.ideographs) w.renderer_set_local_ideographs!(handle, 1);
    if (this.settings.glJsBreaks) w.renderer_set_gl_js_line_breaks!(handle, 1);
    if (scope?.glyphs) w.renderer_set_glyph_cache(handle, scope.glyphs);
    if (scope?.sprites && this.settings.reuseSprites) w.renderer_set_sprite_cache(handle, scope.sprites);
    try {
      const editsJson = this.snapshot.replay;
      if (editsJson) check(w, withText(w, editsJson, (ptr, len) => w.renderer_apply_layer_edits(handle, ptr, len)));
      const core: Core = {
        handle, createdAt: this.settings.clock(), active: 0, hasExportSource: false, retired: false,
        uses: 0, tickets: new Set(), pending, pendingGlyphs, lastGlobalState: null,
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
    return this.settings.ttlMs > 0 && !!(this.settings.onArrival ?? this.settings.onInvalidate);
  }

  private expired(core: Core): boolean {
    return this.settings.clock() - core.createdAt >= this.settings.ttlMs;
  }

  /** Whether the next render needs a new core. */
  private outdated(core: Core): boolean {
    if (this.settings.ttlMs === 0) return core.uses >= OVERLAP_RENDERS;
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
    this.resources.detachAll(core);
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
    this.settings.shared?.assertOpen();
    if (this.core && this.revalidates && this.expired(this.core)) {
      this.wasm.renderer_expire(this.core.handle);
      this.core.createdAt = this.settings.clock();
    }
    if (this.core && this.outdated(this.core)) this.retire();
    let core = this.core;
    if (!core) {
      // Expiring a positive TTL starts a new generation of requests. Zero-TTL
      // batches may still share downloads with an earlier, active batch.
      core = this.createCore(
        args,
        this.settings.ttlMs === 0 ? this.pending : new Map(),
        this.settings.ttlMs === 0 ? this.pendingGlyphs : new Set(),
      );
      this.core = core;
    }
    core.active++;
    core.uses++;
    return core;
  }

  private release(core: Core, free = this.wasm.renderer_free) {
    core.active--;
    if (core.active !== 0) return;
    if (core.sharingViews) {
      this.wasm.renderer_reuse_projected_views!(core.handle, 0);
      core.sharingViews = false;
    }
    if (this.settings.ttlMs === 0 && !core.retired) {
      core.retired = true;
      if (this.core === core) this.core = undefined;
    }
    if (core.retired) {
      core.pixelBuffer = undefined;
      core.pixelWidth = undefined;
      free(core.handle);
    } else if (this.settings.tiles !== 'lru') {
      this.wasm.renderer_trim_tiles(core.handle, this.settings.tiles === 'parent' ? 1 : 0);
    }
  }
}
