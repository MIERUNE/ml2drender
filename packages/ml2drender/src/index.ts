import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import {
  BaseMapRenderer, cacheClock, cacheTiles, cacheTtl, coreBox, coreView, fetchResource, projectedGrid,
  type InitOptions as CommonInitOptions, renderedImage, sourceFiltersJson, prepareStyle, glJsLineBreaks,
  type Crs, type View, warnFailure,
} from './api.ts';
import { createSession, type MapSession, type SnapshotOptions } from './session.ts';
import { canDrawIdeographs, defaultLang, loadIdeographs } from './ideographs.ts';
import { HostImages } from './host-images.ts';
import { type CacheOptions, type SharedCache, WasmCache } from './shared-cache.ts';
import { renderGpuFrame, type SessionSettings, WasmBackend } from './wasm-backend.ts';
import {
  isLocalStyle, loadWasm, packCodepoints, packGlyphs, type PixelPan, sharedWasm,
} from './wasm-bridge.ts';
import { encoder, wasmLimit, withBytes } from './wasm-memory.ts';

export { FeatureSet } from './feature-set.ts';
export { isIndexedCollection } from './snapshot.ts';
export { getFrameUpdate, type FrameUpdate } from './frame-update.ts';
export { warmUp } from './warm-up.ts';
export type { MapImage } from './images.ts';
export type { CacheOptions, SharedCache } from './shared-cache.ts';

export type {
  DisplayFrame, DisplaySession, MapFrame, MapSession, MapSnapshot, PresentedMap, PresentedMapStore,
  RenderHints, RevisionToken, SessionDiagnostic, SessionDiagnosticCode, SnapshotOptions, SubmitOutcome,
} from './session.ts';
export { type Attribution, projectedStyle } from './api.ts';
export {
  fitMercatorBounds, transformGlobeView, transformMercatorView,
  type GlobeProjection, type GlobeTransform, type MercatorFitOptions, type MercatorTransform,
} from './camera.ts';
export {
  createGlobeMotion, createMercatorMotion,
  type MercatorMotion, type MercatorMotionOptions, type MercatorAnimation, type MercatorSample,
} from './motion.ts';
export {
  attachMapCanvas, createCanvasPresenter,
  type MapCanvasController, type MapCanvasOptions, type MapCanvasProjection, type MapCanvasSession,
  type CanvasPresenter, type DisplayPresenter, type ViewportSize,
} from './browser.ts';
export {
  attachMapPicking, type MapPickingFrame, type MapPickingOptions, type MapPickingSession, type MapPointerEvent,
} from './picking.ts';
export type { MapOverlay } from './overlays.ts';
export {
  createOverlayCollector, type OverlayCollector, type OverlayOrderOptions, type OverlayRegistration,
} from './collector.ts';
export {
  createWorkerSession, serveWorkerSession,
  type WorkerEndpoint, type WorkerMapSession, type WorkerPresentedMap, type WorkerPresentedMapStore,
  type WorkerServerContext, type WorkerServerOptions, type WorkerSessionFactory, type WorkerSessionOptions,
} from './worker-session.ts';
export type {
  ClusterFeature, ClusterLeavesOptions, FeatureGeometry, FeatureQueryOptions, FeatureQueryResult,
  QueryGeometry, QueryPoint, RenderedFeature, SourceFeature, SourceQueryOptions, SourceQueryResult, SourceTarget,
} from './query.ts';

export type {
  Crs, FeatureState, ImageFormat, LayerEdit, LngLatBox, OgcTileMatrixSet, ProjectedArea, ProjectedBox, ProjectedRenderer, QuadTileMatrixSet,
  ReadonlyView, RenderedImage, RenderOptions, ResourceFailure, SourceTile, StyleSpecification, Tile, TileMatrix, TileMatrixSet, TileRetention, View,
} from './api.ts';

/** A horizontal GL JS-style SDF at 48 px/em with six texels of padding.
 * Metrics use a 24 px em and exclude the padding. */
export interface LocalGlyph {
  stack: string;
  text: string;
  metrics: { width: number; height: number; left: number; top: number; advance: number };
  data: Uint8Array;
}

/** Missing glyphs of one font stack, passed to `loadGlyphs`. */
export interface GlyphRequest {
  /** Font stack name (same as `{fontstack}` in the style's `glyphs` URL). */
  font: string;
  /** Sorted, unique Unicode code points needed for this font stack (may span multiple 256-codepoint ranges). */
  codepoints: number[];
}

/**
 * Custom loader for SDF glyph PBFs, passed to `MapRenderer.init`.
 * Called with every font stack that still needs code points, each with all missing code points
 * across 256-codepoint ranges. Return one MapLibre glyph PBF (or `null` when unavailable) per
 * request, in the same order as `requests`. A single PBF may contain glyphs from multiple ranges.
 */
export type GlyphLoader = (
  requests: readonly GlyphRequest[],
  signal: AbortSignal,
) => Promise<readonly (Uint8Array | null)[]>;

/** Options of `MapRenderer.init`. */
export interface InitOptions extends CommonInitOptions {
  cache?: CommonInitOptions['cache'] & {
    /** Share compiled base styles, decoded glyphs and sprite sheets within an explicit scope. Requires
     * `ttlMs: 0`. Use separate caches when the same URL can return different bytes. See `createCache`. */
    shared?: SharedCache;
    /** Set it to `false` to keep this renderer's sprite sheets out of `shared`, such as when its loader
     * serves images of the request under a fixed URL. Defaults to `true`. */
    reuseSprites?: boolean;
  };
  /**
   * Supply SDF glyphs by font stack and code points instead of 256-codepoint range URLs through
   * `loadResource`. Overlapping renders on the same renderer deduplicate in-flight code points.
   * With `cache.ttlMs: 0`, pass `cache.shared` to share decoded glyphs across renderers.
   */
  loadGlyphs?: GlyphLoader;
  /**
   * Draw Chinese, Japanese and Korean characters with the device's fonts instead of downloading them.
   * Pass a CSS font family such as `'sans-serif'`, the default of GL JS. As there, it follows the names in
   * `text-font`. The picture then depends on the fonts of the device. Requires `OffscreenCanvas`: hosts
   * without it download these glyphs as usual. Defaults to `'sans-serif'` in `createMapSession` without
   * `loadGlyphs`, and to `false` otherwise.
   */
  localIdeographFontFamily?: string | false;
  /**
   * Language tag for the regional shapes of the characters drawn with `localIdeographFontFamily`, such as `'ja'`.
   * Default: the `lang` of the page, or the browser's language in a worker.
   */
  localIdeographLang?: string;
  /**
   * In blocking draws, discover glyphs as sources arrive, overlapping font I/O with slower tiles.
   * A custom `loadGlyphs` runs once no more tiles with labels are missing. With range URLs, each draw can
   * retain up to 32 MiB of early responses (1 MiB with zero TTL) until rasterization. Default false.
   * A tile with exclusive use of its renderer can paint up to 4 MiB of its final pixels during a slow glyph
   * request. One Wasm instance can hold one such output, including across renderers.
   * Other draws continue loading and paint normally when ready.
   * Painting pauses at the first visible symbol layer, skipping icon-only layers
   * whose filters have already ruled out every feature on every tile.
   * With `onInvalidate`, also start dependent tile and glyph requests between draws.
   * Progressive MapSession views do this automatically.
   */
  overlapGlyphs?: boolean;
  /** Precompiled WASM (required on Cloudflare Workers). Defaults to the bundled asset in browsers. */
  wasm?: WebAssembly.Module;
  /** Maximum linear memory per Wasm instance, in bytes. Defaults to 128 MiB.
   * Accepts 8 MiB through 2 GiB, rounded down to whole 64 KiB pages.
   * Zero-TTL renderers share an instance only with the same module and limit. */
  memoryLimit?: number;
  /** Who decodes WebP and JPEG raster tiles, image sources and simple lossless WebP elevation tiles.
   * `'auto'` (default) lets the host decode WebP off the calling thread where it has `createImageBitmap`
   * and WebCodecs' `VideoFrame`, as browsers do. `'host'` also uses it for JPEG raster/image tiles, whose
   * pixels can differ slightly between hosts. `'wasm'` always decodes in WASM, as do other hosts, images
   * the host rejects, non-`VP8L` elevation tiles and sprites. */
  imageDecoder?: 'auto' | 'host' | 'wasm';
  /** Snapshot local graphemes at init. Requires a font-faces build. */
  localGlyphs?: readonly LocalGlyph[];
  /** Fade text and icons between sequential non-tiled views over this many milliseconds.
   * Default: 0 (static). Requires a positive cache TTL. Render again while isFading is true.
   * @deprecated Animate a map with {@link createMapSession}, which has the same option. */
  symbolFadeDuration?: number;
  /** Opt into progressive non-tiled views. Redraw on notification to pick up
   * loaded resources or receive a background error. Glyphs that arrive close
   * together share a notification. Panning away silences
   * pending tiles unless they overlap a gap at another zoom. After setStyle or
   * editLayers succeeds, only URLs still needed by the current view can
   * trigger notifications or surface queued errors.
   * A failed download is requested again after a delay that grows from 1 second to 1 minute,
   * with a notification when it is time to draw again.
   * Requires retained tiles and a positive TTL. Use one renderer per camera
   * and draw sequentially.
   * @deprecated Draw a map as it loads with {@link createMapSession}. */
  onInvalidate?: () => void;
  /** Receive background resource-fetch failures triggered in `onInvalidate` mode immediately,
   * instead of surfacing them on the next `renderView()` call.
   * @deprecated Draw a map as it loads with {@link createMapSession}, which has the same option. */
  onError?: (error: unknown) => void;
}

/** Create a cache for renderers with `cache.ttlMs: 0`. Share one only when loaders return the same
 * glyph and sprite bytes for the same URL. Use separate caches for different resource scopes. */
export function createCache(options?: CacheOptions): SharedCache {
  return new WasmCache(options, async (cache, glyphs, { font, codepoints }, pbf, module, memoryLimit) => {
    cache.assertOpen();
    const w = await sharedWasm(module, wasmLimit(module, memoryLimit));
    const contents = cache.acquire(w, performance.now());
    if (!contents.glyphs) return false;
    return withBytes(w, encoder.encode(glyphs), (urlPtr, urlLen) => withBytes(w, encoder.encode(font), (fontPtr, fontLen) =>
      withBytes(w, packCodepoints(codepoints), (cpsPtr, cpsLen) => withBytes(w, pbf, (ptr, len) =>
        !!w.glyph_cache_preload(contents.glyphs, urlPtr, urlLen, fontPtr, fontLen, cpsPtr, cpsLen, ptr, len)))));
  });
}

/**
 * Render a MapLibre Style as a static 2D RGBA image.
 *
 * @example
 * ```ts
 * const renderer = await MapRenderer.init(style);
 * const image = await renderer.renderTile({ z: 5, x: 28, y: 12 });
 * const png = await image.toPng();
 * ```
 */
export class MapRenderer extends BaseMapRenderer {
  /** Its WASM instance, which tests read. */
  private readonly backend: WasmBackend;

  private constructor(backend: WasmBackend) {
    super(backend);
    this.backend = backend;
  }

  /** Whether the last completed view needs another render to advance symbol or raster fades.
   * @deprecated Animate a map with {@link createMapSession} and read `needsRedraw` of its frames. */
  get isFading(): boolean { return this.backend.isFading; }

  /** Whether the last rendered view was missing resources.
   * @deprecated Draw a map as it loads with {@link createMapSession} and read `isLoading` of its frames. */
  get isLoading(): boolean { return this.backend.isLoading; }

  /** @internal Private command stream for the WebGPU demo, requiring a prototype Wasm build. */
  [renderGpuFrame](view: View, signal: AbortSignal, crs?: Crs) {
    if (!crs) return this.backend.gpuFrame(coreView(view, false), signal);
    const { projjson, cameraBox } = projectedGrid(this.backend, crs);
    return this.backend.gpuFrame(coreBox(projjson, cameraBox(view)), signal);
  }

  /** @internal Browser experiment. Use the logical view for unsupported cameras or older Wasm builds. */
  async renderPixelPan(view: View, pan: PixelPan, signal?: AbortSignal) {
    const sample = coreView(view, false);
    const { origin: [lng, lat], dx, dy } = pan;
    if (sample.bearing || sample.margin || !Number.isFinite(lng) || !Number.isFinite(lat)
        || dx !== (dx | 0) || dy !== (dy | 0)) return this.renderView(view, { signal });
    // Snapshot the anchor too. Other draws may use the same instance between resource arrivals.
    const input = { ...sample, pan: { origin: [lng, lat] as View['center'], dx, dy } };
    return renderedImage(this.backend, input, await this.backend.render(input, undefined, signal));
  }

  /** Snapshot a style object and load the renderer. Resource URLs are passed to `loadResource` as written. */
  static async init(style: StyleSpecification, options: InitOptions = {}): Promise<MapRenderer> {
    return new MapRenderer(await createBackend(style, options));
  }
}

async function createBackend(
  style: StyleSpecification, options: InitOptions,
  session?: SessionSettings,
): Promise<WasmBackend> {
  const { queryable = false, reusePixelBuffer = false, retryPolicy = 'backoff', onArrival } = session ?? {};
  const ttlMs = cacheTtl(options);
  const tiles = cacheTiles(options);
  if (options.onInvalidate && (!ttlMs || tiles !== 'lru')) {
    throw new RangeError('onInvalidate requires a positive cache.ttlMs and LRU tile retention');
  }
  const duration = options.symbolFadeDuration ?? 0;
  if (!Number.isFinite(duration) || duration < 0) throw new RangeError('symbolFadeDuration must be finite and non-negative');
  if (duration && !ttlMs) throw new RangeError('symbolFadeDuration requires a positive cache.ttlMs');
  const decoder = options.imageDecoder ?? 'auto';
  if (!['auto', 'host', 'wasm'].includes(decoder)) throw new TypeError("imageDecoder must be 'auto', 'host' or 'wasm'");
  const loadResource = options.loadResource ?? fetchResource;
  if (options.loadGlyphs !== undefined && typeof options.loadGlyphs !== 'function') {
    throw new TypeError('loadGlyphs must be a function');
  }
  if (options.overlapGlyphs !== undefined && typeof options.overlapGlyphs !== 'boolean') {
    throw new TypeError('overlapGlyphs must be a boolean');
  }
  const family = options.localIdeographFontFamily;
  if (family !== undefined && family !== false && (typeof family !== 'string' || !family.trim())) {
    throw new TypeError('localIdeographFontFamily must be a CSS font family or false');
  }
  const shared = options.cache?.shared;
  if (shared !== undefined && !(shared instanceof WasmCache)) throw new TypeError('Use createCache() for cache.shared');
  // Renderers that keep resources have a WASM instance of their own.
  if (shared && ttlMs) throw new RangeError('cache.shared requires cache.ttlMs: 0');
  const glJsBreaks = glJsLineBreaks(options);
  const module = options.wasm;
  const limit = wasmLimit(module, options.memoryLimit);
  const sourceFilters = sourceFiltersJson(options);
  const [prepared, snapshot] = prepareStyle(style, sourceFilters, session ? 'session' : undefined);
  const reuseStyle = shared ? shared.reuseStyle && options.cache?.reuseStyle !== false : !!options.cache?.reuseStyle;
  const input = options.localGlyphs?.length
    ? {json: prepared, glyphs: packGlyphs(options.localGlyphs), key: Symbol()}
    : reuseStyle ? prepared : encoder.encode(prepared);
  const instance = ttlMs === 0 ? sharedWasm(module, limit) : loadWasm(module, limit);
  const wasm = await instance;
  shared?.assertOpen();
  if (queryable && !wasm.renderer_enable_feature_queries) {
    throw new Error('This WASM build does not support rendered feature queries');
  }
  if (options.loadGlyphs && (!wasm.renderer_set_external_glyphs || !wasm.renderer_glyph_needs || !wasm.renderer_provide_glyphs)) {
    throw new Error('This WASM build does not support loadGlyphs');
  }
  if (family && !wasm.renderer_set_local_ideographs) {
    throw new Error('This WASM build does not support localIdeographFontFamily');
  }
  if (glJsBreaks && !wasm.renderer_set_gl_js_line_breaks) {
    throw new Error("This WASM build does not support lineBreaking: 'gl-js'");
  }
  if (isLocalStyle(input) && (!wasm.style_compile_with_local_glyphs || !wasm.renderer_set_compiled_style)) {
    throw new Error('Local glyphs require a WASM build with font-faces');
  }
  const ideographs = family && canDrawIdeographs()
    ? { font: { family, lang: options.localIdeographLang ?? defaultLang() }, glyphs: await loadIdeographs() }
    : undefined;
  return new WasmBackend({
    module,
    instance,
    loadResource,
    loadGlyphs: options.loadGlyphs,
    overlapGlyphs: options.overlapGlyphs ?? false,
    ideographs,
    glJsBreaks,
    hostImages: decoder === 'wasm' ? undefined : new HostImages(decoder === 'host'),
    ttlMs,
    tiles,
    clock: cacheClock(options),
    shared,
    reuseStyle,
    reuseSprites: options.cache?.reuseSprites ?? true,
    fadeDuration: duration,
    queryable,
    reusePixelBuffer,
    onInvalidate: options.onInvalidate,
    onError: options.onError,
    onResourceError: options.onResourceError,
    retryPolicy,
    onArrival,
  }, wasm, input, snapshot, sourceFilters);
}

/** How a progressive session handles failed background downloads. */
export type RetryPolicy = 'backoff' | 'manual';

/** Options for a declarative map session. */
export type SessionOptions = Omit<InitOptions, 'onInvalidate' | 'onError' | 'symbolFadeDuration'> & SnapshotOptions & {
  /** Fade text and icons between views over this many milliseconds. Default: 0 (static).
   * Requires a positive cache TTL. Render again while `needsRedraw` of the frame is true. */
  symbolFadeDuration?: number;
  /** Draw what has loaded and notify subscribers when more arrives. After the first draw,
   * dependent downloads can start between frames, even while the host waits to redraw.
   * Set it to `false` for a single complete picture, such as an export. Then `render()`
   * waits for every resource. Defaults to `true`
   * with the default cache, and to `false` with `cache.ttlMs: 0` or a `cache.tiles` other than `"lru"`. */
  progressive?: boolean;
  /** Receive a failed download in progressive mode. Defaults to `console.error`. The session keeps
   * drawing the resources it has. Also receives a crash of the renderer, such as running out of
   * `memoryLimit`, when the session starts a new one and draws again. That happens once per submitted
   * revision. If it crashes again, `render()` rejects until the next revision. With `retryPolicy: 'backoff'` (default), later renders request a
   * failed URL again after a growing delay; with `retryPolicy: 'manual'`, retries happen only when
   * the host calls `session.retryFailed()`. */
  onError?: (error: unknown) => void;
  /** When to retry a failed progressive download. `'backoff'` (default) retries on later renders
   * after an exponential delay (1s..60s) and also honors `session.retryFailed()`. `'manual'` never
   * retries automatically on later renders, pans, or clock advances; only `session.retryFailed()`
   * requests a retry. */
  retryPolicy?: RetryPolicy;
  /**
   * Reuse one RGBA pixel buffer across successive renders of this session, patching only dirty
   * rectangles from Wasm linear memory on stationary partial redraws instead of copying the full
   * framebuffer every frame. Only enable when each frame is consumed (e.g. uploaded to a canvas)
   * before the next `render()` begins, since later renders overwrite `frame.image.data` in place.
   * Defaults to `false`.
   * @experimental
   */
  reusePixelBuffer?: boolean;
};

/** Create a declarative map session. Submissions can start before Wasm finishes loading. */
export function createMapSession(options: SessionOptions = {}): MapSession {
  const {
    queryable, reusePixelBuffer = false, retryPolicy = 'backoff',
    onError = (error: unknown) => console.error(error), onResourceError = warnFailure,
    // A host that supplies its own glyphs expects them to be used.
    localIdeographFontFamily = options.loadGlyphs ? false : 'sans-serif',
  } = options;
  if (typeof reusePixelBuffer !== 'boolean') throw new TypeError('reusePixelBuffer must be a boolean');
  if (retryPolicy !== 'backoff' && retryPolicy !== 'manual') throw new TypeError("retryPolicy must be 'backoff' or 'manual'");
  return createSession(async (style, invalidate) => {
    const progressive = options.progressive ?? (cacheTtl(options) > 0 && cacheTiles(options) === 'lru');
    return createBackend(
      style,
      { ...options, localIdeographFontFamily, onInvalidate: progressive ? invalidate : undefined, onError, onResourceError },
      { queryable, reusePixelBuffer, retryPolicy, onArrival: invalidate },
    );
  }, options, !!(options.cache?.shared || options.cache?.reuseStyle), error => {
    const reason = error instanceof Error ? error.message : String(error);
    onError(new Error(`The renderer crashed and was restarted: ${reason}`, { cause: error }));
  });
}
