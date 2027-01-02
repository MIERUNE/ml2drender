import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import {
  BaseMapRenderer, cacheTiles, cacheTtl, type InitOptions as CommonInitOptions, warnFailure,
} from './api.ts';
import { createBackend } from './create-backend.ts';
import { CompiledStyle, type CompileStyleOptions } from './compiled-style.ts';
import { createSession, type MapSession, type SnapshotOptions } from './session.ts';
import { type CacheOptions, type SharedCache, WasmCache } from './shared-cache.ts';
import { type GpuPainter, openPainter, type PainterOption } from './gpu-painter.ts';
import type { WasmBackend } from './wasm-backend.ts';
import { packCodepoints, sharedWasm } from './wasm-bridge.ts';
import { encoder, wasmLimit, withBytes } from './wasm-memory.ts';

export { CompiledStyle, type CompileStyleOptions };
export type { ProjectedBatch, ProjectedBatches } from './projected-batches.ts';
export type { VertexCandidate, VertexQueryOptions } from './nearest-vertices.ts';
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
export type { MapOverlay } from './overlays.ts';
export {
  createOverlayCollector, type OverlayCollector, type OverlayOrderOptions, type OverlayRegistration,
} from './collector.ts';
export type {
  ClusterFeature, ClusterLeavesOptions, FeatureGeometry, FeatureQueryOptions, FeatureQueryResult,
  QueryGeometry, QueryPoint, RenderedFeature, SourceFeature, SourceQueryOptions, SourceQueryResult, SourceTarget,
} from './query.ts';

export type {
  Crs, CrsScreenTransform, FeatureState, ImageFormat, LngLatBox, OgcTileMatrixSet, ProjectedArea, ProjectedBox, ProjectedRenderer, QuadTileMatrixSet,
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
    /** Share compiled base styles, decoded glyphs and sprite sheets within an explicit scope. Defaults
     * `ttlMs` to `0`; a positive `ttlMs` is rejected. Use separate caches when the same URL can return
     * different bytes. See `createCache`. */
    shared?: SharedCache;
    /**
     * Reuse compiled styles across resource expiration. Defaults to false unless an explicit Wasm cache enables it.
     * Each Wasm instance retains up to four styles within an estimated 32 MiB
     * budget for JSON keys, compiled data and inline GeoJSON indexes. Larger
     * styles still render without reuse. With zero TTL, renderers of the same
     * Wasm module share the cache. Downloaded resources still follow ttlMs.
     */
    reuseStyle?: boolean;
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
   * retain up to 32 MiB of early responses (1 MiB with zero TTL) until rasterization.
   * By default, only Web Mercator tiles without a `margin` do this. Pictures that need several vector tiles
   * spend more CPU time with it, as each arrival scans the labels again. `true` applies it to every blocking draw,
   * `false` to none.
   * A tile with exclusive use of its renderer can paint up to 4 MiB of its final pixels during a slow glyph
   * request. One Wasm instance can hold one such output, including across renderers.
   * Other draws continue loading and paint normally when ready.
   * Painting pauses at the first visible symbol layer, skipping icon-only layers
   * whose filters have already ruled out every feature on every tile.
   * Progressive MapSession views also start dependent tile and glyph requests between draws, regardless of this option.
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

  /** Snapshot a style object (or reuse a {@link CompiledStyle}) and load the renderer. Resource URLs are passed to `loadResource` as written. */
  static async init(style: StyleSpecification | CompiledStyle, options: InitOptions = {}): Promise<MapRenderer> {
    return new MapRenderer(await createBackend(style, options));
  }
}

/** How a progressive session handles failed background downloads. */
export type RetryPolicy = 'backoff' | 'manual';

/** Options for a declarative map session. */
export type SessionOptions = InitOptions & SnapshotOptions & {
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
  const open = (options as PainterOption)[openPainter];
  let opening: Promise<GpuPainter | string> | undefined;
  let painter: GpuPainter | undefined;
  let disposed = false;
  let redraw = () => {};
  const session = createSession(async (style, invalidate) => {
    // A later style can have a core of its own, but the session has one device.
    redraw = invalidate;
    opening ??= open?.(() => redraw()).then(
      opened => {
        if (disposed) opened.dispose();
        return painter = opened;
      },
      error => error instanceof Error ? error.message : String(error),
    );
    const gpu = await opening;
    const ttlMs = cacheTtl(options, options.cache?.shared ? 0 : undefined);
    const progressive = options.progressive ?? (ttlMs > 0 && cacheTiles(options) === 'lru');
    const cpuFallback = typeof gpu === 'object'
      ? () => createBackend(
        style,
        { ...options, wasm: undefined, localIdeographFontFamily, onResourceError },
        {
          queryable, reusePixelBuffer, retryPolicy, symbolFadeDuration: options.symbolFadeDuration, onError,
          onArrival: invalidate, onInvalidate: progressive ? invalidate : undefined,
        },
      )
      : undefined;
    return createBackend(
      style,
      { ...options, ...(open && { wasm: typeof gpu === 'object' ? gpu.module : undefined }), localIdeographFontFamily, onResourceError },
      {
        queryable, reusePixelBuffer, retryPolicy, symbolFadeDuration: options.symbolFadeDuration, onError,
        onArrival: invalidate, onInvalidate: progressive ? invalidate : undefined, painter: gpu, cpuFallback,
      },
    );
  }, options, !!(options.cache?.shared || options.cache?.reuseStyle), error => {
    const reason = error instanceof Error ? error.message : String(error);
    onError(new Error(`The renderer crashed and was restarted: ${reason}`, { cause: error }));
  });
  return open ? {
    ...session,
    dispose() {
      disposed = true;
      session.dispose();
      painter?.dispose();
    },
  } : session;
}
