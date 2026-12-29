import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { forgetFeatureState, syncFeatureState } from './feature-state.ts';
import {
  abortReason, type Backend, BaseMapRenderer, type CameraMath, type CoreBox, type CoreState, type CoreView, cacheClock, cacheTiles, cacheTtl,
  coreView, fetchResource, mercatorY, type ReadonlyView, type InitOptions as CommonInitOptions, pixelSize, renderedImage, type RenderResult, resourceBytes, type ResourceFailure, sourceFiltersJson,
  styleJson, StyleSnapshot, type View,
  type FeatureIndex, type FrameOptions, type ScreenCamera, throwIfAborted, type TileRetention, warnFailure,
} from './api.ts';
import { constrainY, worldSize } from './camera.ts';
import { createSession, type MapSession, type SnapshotOptions } from './session.ts';
import { Arrivals, glyphPattern } from './arrivals.ts';
import { canDrawIdeographs, defaultLang, type IdeographFont, type Ideographs, loadIdeographs } from './ideographs.ts';
import type { StyleEdit } from './snapshot.ts';
import { HostImages, isSimpleLosslessWebp } from './host-images.ts';
import { clearUpdate, getUpdateToken, patchPixelBuffer, readUpdate, recordUpdate } from './frame-update.ts';
import { equalBytes, syncImages, type ImageSet } from './images.ts';
import { brokenInstances, type CacheExports, type CacheOptions, type SharedCache, Styles, WasmCache } from './shared-cache.ts';

export { getFrameUpdate, type FrameUpdate } from './frame-update.ts';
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
export type { MapOverlay } from './overlays.ts';
export {
  createOverlayCollector, type OverlayCollector, type OverlayOrderOptions, type OverlayRegistration,
} from './collector.ts';
export {
  createWorkerSession, serveWorkerSession,
  type WorkerEndpoint, type WorkerMapSession, type WorkerPresentedMap, type WorkerPresentedMapStore,
  type WorkerServerContext, type WorkerServerOptions, type WorkerSessionFactory, type WorkerSessionOptions,
} from './worker-session.ts';
export type { FeatureQueryOptions, FeatureQueryResult, QueryGeometry, QueryPoint, RenderedFeature } from './query.ts';

export type {
  Crs, FeatureState, LayerEdit, LngLatBox, OgcTileMatrixSet, ProjectedArea, ProjectedBox, ProjectedRenderer, QuadTileMatrixSet,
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
   * without it download these glyphs as usual. Default false.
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
   * Progressive views already consume arrivals as they render.
   */
  overlapGlyphs?: boolean;
  /** Precompiled WASM (required on Cloudflare Workers). Defaults to the bundled asset in browsers. */
  wasm?: WebAssembly.Module;
  /** Who decodes WebP and JPEG raster tiles, image sources and simple lossless WebP elevation tiles.
   * `'auto'` (default) lets the host decode WebP off the calling thread where it has `createImageBitmap`
   * and WebCodecs' `VideoFrame`, as browsers do. `'host'` also uses it for JPEG raster/image tiles, whose
   * pixels can differ slightly between hosts. `'wasm'` always decodes in WASM, as do other hosts, images
   * the host rejects, non-`VP8L` elevation tiles and sprites. */
  imageDecoder?: 'auto' | 'host' | 'wasm';
  /** Snapshot local graphemes at init. Requires a font-faces build. */
  localGlyphs?: readonly LocalGlyph[];
  /** Fade text and icons between sequential non-tiled views over this many milliseconds.
   * Default: 0 (static). Requires a positive cache TTL. Render again while isFading is true. */
  symbolFadeDuration?: number;
  /** Opt into progressive non-tiled views. Redraw on notification to pick up
   * loaded resources or receive a background error. Panning away silences
   * pending tiles unless they overlap a gap at another zoom. After setStyle or
   * editLayers succeeds, only URLs still needed by the current view can
   * trigger notifications or surface queued errors.
   * Requires retained tiles and a positive TTL. Use one renderer per camera
   * and draw sequentially. */
  onInvalidate?: () => void;
  /** Receive background resource-fetch failures triggered in `onInvalidate` mode immediately,
   * instead of surfacing them on the next `renderView()` call. */
  onError?: (error: unknown) => void;
}

interface WasmExports extends CacheExports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  out_ptr(): number;
  out_len(): number;
  out_update?(): number;
  clear_out?(): void;
  style_compile(ptr: number, len: number): number;
  validate_overlay(ptr: number, len: number): number;
  validate_style(ptr: number, len: number): number;
  style_compile_with_local_glyphs?(ptr: number, len: number, glyphs: number, size: number): number;
  renderer_set_compiled_style?(handle: number, style: number): number;
  style_free(handle: number): void;
  renderer_from_style(style: number, ...view: ViewArgs): number;
  renderer_new(stylePtr: number, styleLen: number, ...view: ViewArgs): number;
  renderer_new_checked?: WasmExports['renderer_new'];
  renderer_set_view(handle: number, ...view: ViewArgs): void;
  renderer_set_pixel_pan?(handle: number, lng: number, lat: number, zoom: number, width: number, height: number,
    pixelRatio: number, originLng: number, originLat: number, dx: number, dy: number): void;
  renderer_screen_camera(handle: number): number;
  renderer_screen_center?(handle: number): number;
  renderer_enable_feature_queries(handle: number): void;
  renderer_take_feature_index(handle: number): number;
  feature_index_query(index: number, ptr: number, len: number): number;
  feature_index_free(index: number): void;
  screen_point(lng: number, lat: number, zoom: number, bearing: number, width: number, height: number,
    pixelRatio: number, weight: number, inverse: number, x: number, y: number): number;
  renderer_set_projected_view(handle: number, projjsonPtr: number, projjsonLen: number, minX: number, minY: number, maxX: number, maxY: number, bearing: number, width: number, height: number, pixelRatio: number, margin: number, tiled: number): number;
  renderer_reuse_projected_views?(handle: number, enabled: number): void;
  renderer_set_ticket(handle: number, ticket: number): void;
  renderer_trim_tiles(handle: number, keepParent: number): void;
  renderer_set_keep_buckets(handle: number, keep: number): void;
  renderer_set_glyph_cache(handle: number, cache: number): void;
  renderer_set_sprite_cache(handle: number, cache: number): void;
  renderer_set_external_glyphs?(handle: number, enabled: number): void;
  renderer_set_local_ideographs?(handle: number, enabled: number): void;
  renderer_local_glyph_needs?(handle: number): number;
  renderer_provide_local_glyphs?(handle: number, fontPtr: number, fontLen: number, dataPtr: number, dataLen: number): number;
  renderer_needs(handle: number): number;
  renderer_progressive_needs?(handle: number): number;
  renderer_glyph_needs?(handle: number): number;
  renderer_prepare_base?(handle: number): number;
  renderer_discard_base?(handle: number, ticket: number): void;
  renderer_labels_pending?(r: number): number;
  renderer_expire(handle: number): void;
  renderer_stale(handle: number): number;
  renderer_provide(handle: number, urlPtr: number, urlLen: number, dataPtr: number, dataLen: number, found: number): void;
  renderer_provide_glyphs?(
    handle: number, fontPtr: number, fontLen: number, cpsPtr: number, cpsLen: number,
    dataPtr: number, dataLen: number, found: number,
  ): void;
  renderer_wants_pixels?(handle: number, urlPtr: number, urlLen: number): number;
  renderer_provide_decoded?(handle: number, urlPtr: number, urlLen: number, dataPtr: number, dataLen: number,
    rgbaPtr: number, rgbaLen: number, width: number, height: number): void;
  renderer_provide_part?(handle: number, urlPtr: number, urlLen: number, dataPtr: number, dataLen: number, total: number): void;
  renderer_render_frame(handle: number, oldest: number, time: number): number;
  renderer_render_frame_ms?(handle: number, oldest: number, nowMs: number, symbolFadeDuration: number): number;
  renderer_attributions?(handle: number): number | void;
  renderer_take_failures?(handle: number): number;
  renderer_render(handle: number, oldest: number): number;
  renderer_set_export_source(handle: number, ptr: number, len: number): number;
  renderer_set_global_state(handle: number, ptr: number, len: number): number;
  renderer_set_feature_states(handle: number, ptr: number, len: number): number;
  renderer_sync_feature_states?(handle: number, base: number, ptr: number, len: number): number;
  renderer_set_style(handle: number, ptr: number, len: number): number;
  renderer_apply_layer_edits(handle: number, ptr: number, len: number): number;
  renderer_sync_images(handle: number, base: number, ptr: number, len: number, dataPtr: number, dataLen: number): number;
  renderer_export_tile(handle: number, oldest: number): number;
  encode_png(ptr: number, len: number, width: number, height: number): number;
  encode_webp(ptr: number, len: number, width: number, height: number): number;
  encode_jpeg(ptr: number, len: number, width: number, height: number, quality: number): number;
  renderer_retained_rgba?(handle: number, width: number, height: number): number;
  renderer_free(handle: number): void;
  projection_new(ptr: number, len: number): number;
  projection_forward(handle: number, lng: number, lat: number): number;
  projection_inverse(handle: number, x: number, y: number): number;
  projection_free(handle: number): void;
  tile_camera(z: number, x: number, y: number, size: number): number;
  fit_lng_lat(west: number, south: number, east: number, north: number, size: number): number;
  fit_size(dx: number, dy: number, size: number): void;
  camera_bbox(x: number, y: number, zoom: number, unit: number, width: number, height: number): void;
  tile_matrix(projjsonPtr: number, projjsonLen: number, gridPtr: number, gridLen: number, z: number, x: number, y: number): number;
  xy_ptr(): number;
}

type PixelPan = { origin: View['center']; dx: number; dy: number };

// Always measure from the gesture start. Dropped frames and fractional DPR must
// not accumulate rounding errors. Rust validates the result against its camera.
function panView(view: CoreView, start: ReadonlyView): CoreView & { pan?: PixelPan } {
  if (view.tiled || view.bearing || view.margin || start.bearing || start.margin
      || start.zoom !== view.zoom || start.width !== view.width || start.height !== view.height
      || (start.pixelRatio ?? 1) !== view.pixelRatio) return view;
  const [lng, lat] = start.center;
  if (!Number.isFinite(lng) || !Number.isFinite(lat)) return view;
  const world = worldSize(view.zoom);
  const scale = world * view.pixelRatio;
  const y = (latitude: number) => constrainY(mercatorY(latitude), view.height, world);
  const dx = Math.round((view.lng - lng) / 360 * scale);
  const dy = Math.round((y(view.lat) - y(lat)) * scale);
  if (dx !== (dx | 0) || dy !== (dy | 0)) return view;
  return { ...view, pan: { origin: [lng, lat], dx, dy } };
}

/** `tiled`: 1 for a tile of a grid, whose labels are placed so that the tiles join (the core's `View::tiled`). */
type ViewArgs = [lng: number, lat: number, zoom: number, bearing: number, width: number, height: number, pixelRatio: number, margin: number, tiled: number];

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
interface Download {
  request: Promise<void>;
  controller: AbortController;
  /** The newest ticket of each core that takes the result. */
  waiters: Map<Core, number>;
  /** Renders that still wait. */
  liveWaiters: number;
}

interface PendingRequest extends Download {
  glyphWaiters?: Set<Arrivals>;
}

interface PendingGlyphBatch extends Download {
  requests: GlyphRequest[];
  covered: Map<string, Set<number>>;
}

function join(download: Download, core: Core, ticket: number): void {
  download.waiters.set(core, Math.max(download.waiters.get(core) ?? 0, ticket));
  download.liveWaiters++;
}

/** Wait for a download that `signal` can leave. The last render to leave cancels it, after `forget`. */
function waitFor(download: Download, signal: AbortSignal | undefined, forget: () => void): Promise<void> {
  if (!signal) return download.request;
  return new Promise((resolve, reject) => {
    const leave = () => {
      const reason = abortReason(signal);
      if (--download.liveWaiters === 0) {
        forget();
        download.controller.abort(reason);
      }
      reject(reason);
    };
    if (signal.aborted) return leave();
    signal.addEventListener('abort', leave, { once: true });
    const settle = (done: () => void) => {
      signal.removeEventListener('abort', leave);
      done();
    };
    download.request.then(() => settle(resolve), error => settle(() => reject(error)));
  });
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

type Requests = Map<string, PendingRequest>;
type GlyphRequests = Set<PendingGlyphBatch>;
// Bound the lifetime of a zero-TTL core even under continuous traffic.
const OVERLAP_RENDERS = 16;
const MAX_RETRY_MS = 60_000;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** The bundled module, compiled once. */
let bundled: Promise<WebAssembly.Module> | undefined;

async function loadWasm(module: WebAssembly.Module | undefined): Promise<WasmExports> {
  if (!module) {
    // Vite bundles this asset for browsers. Workers supply their imported module and
    // never fetch or compile WASM at runtime. Fetched directly: `loadResource` serves the style.
    if (!bundled) {
      const url = new URL('../wasm/ml2drender_wasm.wasm', import.meta.url).href;
      bundled = fetch(url).then(async (response) => {
        if (!response.ok) {
          await response.body?.cancel();
          if (response.status === 404) throw new Error(`WASM not found: ${url}`);
          throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
        }
        if (response.headers.get('content-type') === 'application/wasm' && WebAssembly.compileStreaming) {
          return WebAssembly.compileStreaming(response);
        }
        return WebAssembly.compile(await response.arrayBuffer());
      });
      // A failed load is retried by the next call.
      bundled.catch(() => { bundled = undefined; });
    }
    module = await bundled;
  }
  const instance = await WebAssembly.instantiate(module);
  return instance.exports as unknown as WasmExports;
}

// Consume the view synchronously, before another Wasm call can replace it.
function withOutput<T>(w: WasmExports, read: (view: Uint8Array<ArrayBuffer>) => T): T {
  try {
    return read(new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()));
  } finally {
    w.clear_out?.();
  }
}

function outputText(w: WasmExports): string {
  return withOutput(w, bytes => decoder.decode(bytes));
}

/** Throw the message of a failed call, which left it in the output. */
function check(w: WasmExports, ok: unknown): asserts ok {
  if (!ok) throw new Error(outputText(w));
}

function readGlyphNeeds(w: WasmExports, count: number): GlyphRequest[] {
  return withOutput(w, (bytes) => {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const requests: GlyphRequest[] = [];
    let offset = 0;
    for (let i = 0; i < count; i++) {
      const fontLen = view.getUint32(offset, true);
      offset += 4;
      const font = decoder.decode(bytes.subarray(offset, offset + fontLen));
      offset += fontLen;
      const cpCount = view.getUint32(offset, true);
      offset += 4;
      const codepoints = new Array<number>(cpCount);
      for (let j = 0; j < cpCount; j++) {
        codepoints[j] = view.getUint32(offset, true);
        offset += 4;
      }
      requests.push({ font, codepoints });
    }
    return requests;
  });
}

function packCodepoints(codepoints: readonly number[]): Uint8Array {
  const bytes = new Uint8Array(codepoints.length * 4);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < codepoints.length; i++) view.setUint32(i * 4, codepoints[i]!, true);
  return bytes;
}

// Only the WOFF2 decoder can consume parts directly. Other formats would
// keep both the transfer buffer and a reassembled copy in WASM memory.
const PART_BYTES = 1 << 20;
const WOFF2_SIGNATURE = 0x774f4632; // wOF2

function withBytes<T>(w: WasmExports, bytes: Uint8Array, call: (ptr: number, len: number) => T): T {
  if (bytes.length === 0) {
    try {
      return call(0, 0);
    } catch (error) {
      if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(w);
      throw error;
    }
  }
  const ptr = w.alloc(bytes.length);
  new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
  try {
    return call(ptr, bytes.length);
  } catch (error) {
    // A trap may have left the allocator unusable, even in an outer withBytes.
    if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(w);
    throw error;
  } finally {
    if (!brokenInstances.has(w)) w.dealloc(ptr, bytes.length);
  }
}

function withText<T>(w: WasmExports, text: string, call: (ptr: number, len: number) => T): T {
  return withBytes(w, encoder.encode(text), call);
}

// Each local font snapshot has its own cache key. Never share the result of
// is-supported-script or a label bucket between two different font tables.
interface LocalStyle { json: string; glyphs: Uint8Array; key: symbol }

function isLocalStyle(style: string | Uint8Array | LocalStyle): style is LocalStyle {
  return typeof style !== 'string' && 'glyphs' in style;
}

function packGlyphs(glyphs: readonly LocalGlyph[]): Uint8Array {
  const records = glyphs.map(g => ({stack: encoder.encode(g.stack), text: encoder.encode(g.text), glyph: g}));
  const total = records.reduce((n, {stack, text, glyph}) => n + 52 + stack.length + text.length + glyph.data.length, 0);
  if (total > 0xffffffff) throw new RangeError('Local glyph table is too large');
  const bytes = new Uint8Array(total);
  const view = new DataView(bytes.buffer);
  let offset = 0;
  for (const {stack, text, glyph: {metrics: m, data}} of records) {
    for (const size of [stack.length, text.length, data.length]) {
      view.setUint32(offset, size, true);
      offset += 4;
    }
    for (const metric of [m.width, m.height, m.left, m.top, m.advance]) {
      view.setFloat64(offset, metric, true);
      offset += 8;
    }
    for (const field of [stack, text, data]) {
      bytes.set(field, offset);
      offset += field.length;
    }
  }
  return bytes;
}

// Shared renderers have no retained resources. Only their compiled styles can
// survive a render. Ordinary styles use the exact JSON snapshot as the key.
const STYLE_LIMIT = 4;
const styles = new WeakMap<WasmExports, Styles>();

function compileHandle(w: WasmExports, style: string | Uint8Array | LocalStyle): number {
  const handle = isLocalStyle(style)
    ? withText(w, style.json, (ptr, len) =>
        withBytes(w, style.glyphs, (p, n) => w.style_compile_with_local_glyphs!(ptr, len, p, n)))
    : withBytes(w, typeof style === 'string' ? encoder.encode(style) : style, (ptr, len) => w.style_compile(ptr, len));
  check(w, handle);
  return handle;
}

// Look up the handle immediately before renderer_from_style, with no await in
// between. A MapRenderer can outlive any number of evictions.
function cachedStyle(w: WasmExports, style: string | LocalStyle, layers: number, scope?: Styles): number | undefined {
  const id = typeof style === 'string' ? style : style.key;
  let owner = scope ?? styles.get(w);
  if (!owner) {
    owner = new Styles();
    styles.set(w, owner);
  }
  const cache = owner.entries;
  const hit = cache.get(id);
  if (hit) {
    cache.delete(id);
    cache.set(id, hit);
    return hit.handle;
  }
  // Estimate before compiling so the new style can reuse evicted memory.
  // Allow two bytes per UTF-16 unit for the key, four for compiled data and
  // inline sources, plus layer overhead. See docs/measurements/style-cache.md.
  const bytes = 6 * (typeof style === 'string' ? style.length : style.json.length)
    + 2048 * layers + (typeof style === 'string' ? 0 : style.glyphs.byteLength);
  if (bytes > owner.limit) return undefined;
  let total = bytes + owner.size;
  for (const [key, old] of cache) {
    if (cache.size < STYLE_LIMIT && total <= owner.limit) break;
    cache.delete(key);
    w.style_free(old.handle);
    total -= old.bytes;
  }
  const handle = compileHandle(w, style);
  cache.set(id, { handle, bytes });
  return handle;
}

/**
 * One WASM instance per module (the bundled one under `undefined`), shared by renderers that keep
 * nothing between renders (`ttlMs` 0): memory freed by one render is reused by the next. (WASM memory never shrinks, and an instance per renderer holds its own until collected;
 * on Cloudflare Workers all of it counts towards the isolate's 128 MB.) A renderer that keeps
 * resources gets its own instance, which goes with it.
 */
const instances = new Map<WebAssembly.Module | undefined, Promise<WasmExports>>();
// One handle per instance, including when callers discard zero-TTL renderers
// without disposing them. The handle is used only in synchronous calls.
const projections = new WeakMap<WasmExports, { key: string; handle: number }>();

function sharedWasm(module: WebAssembly.Module | undefined): Promise<WasmExports> {
  let instance = instances.get(module);
  if (!instance) {
    const loading = loadWasm(module);
    instances.set(module, loading);
    // A failed load is retried by the next call.
    loading.catch(() => { if (instances.get(module) === loading) instances.delete(module); });
    instance = loading;
  }
  return instance;
}

/** Create a cache for renderers with `cache.ttlMs: 0`. Share one only when loaders return the same
 * glyph and sprite bytes for the same URL. Use separate caches for different resource scopes. */
export function createCache(options?: CacheOptions): SharedCache {
  return new WasmCache(options, async (cache, glyphs, { font, codepoints }, pbf, module) => {
    cache.assertOpen();
    const w = await sharedWasm(module);
    const contents = cache.acquire(w, performance.now());
    if (!contents.glyphs) return false;
    return withBytes(w, encoder.encode(glyphs), (urlPtr, urlLen) => withBytes(w, encoder.encode(font), (fontPtr, fontLen) =>
      withBytes(w, packCodepoints(codepoints), (cpsPtr, cpsLen) => withBytes(w, pbf, (ptr, len) =>
        !!w.glyph_cache_preload(contents.glyphs, urlPtr, urlLen, fontPtr, fontLen, cpsPtr, cpsLen, ptr, len)))));
  });
}

/** Later loads get a new instance. */
function discardInstance(module: WebAssembly.Module | undefined, instance: Promise<WasmExports>, w: WasmExports) {
  brokenInstances.add(w);
  styles.delete(w);
  if (instances.get(module) === instance) instances.delete(module);
}

/** One allocation in 32-bit Wasm holds less than 2 GiB, at 4 bytes per pixel. */
const MAX_PIXELS = 2 ** 29 - 1;

/** Reject a picture that would crash the instance. The core has its own limit for projected views. */
function assertDrawable(view: CoreView | CoreBox): void {
  const { width, height } = pixelSize(view);
  if ('projjson' in view || width * height <= MAX_PIXELS) return;
  throw new RangeError(`The image would be ${width} x ${height} device pixels. WebAssembly can draw at most ${MAX_PIXELS} pixels (about 23170 x 23170). Draw it in smaller parts`);
}

/** The arguments of `renderer_new` and `renderer_set_view` (the camera of a box is set by `setView`). */
function viewArgs(view: CoreView | CoreBox): ViewArgs {
  const tiled = Number(view.tiled);
  // The initial camera of a box is replaced before the first `needs`.
  if ('projjson' in view) return [0, 0, 0, 0, view.width, view.height, view.pixelRatio, 0, tiled];
  return [view.lng, view.lat, view.zoom, view.bearing, view.width, view.height, view.pixelRatio, view.margin, tiled];
}

// Retain only the numeric view and stateless Wasm functions. The renderer
// handle can expire immediately after this render, even with the frame on screen.
function screenCamera(w: WasmExports, handle: number, view: CoreView): ScreenCamera {
  if (!w.renderer_screen_camera(handle)) throw new Error('Expected a style camera');
  const [zoom, weight] = new Float64Array(w.memory.buffer, w.xy_ptr(), 2);
  const { bearing, width, height, pixelRatio } = view;
  // The requested view stays logical. Capture the actual center for picking
  // before another render can change this handle.
  const [lng, lat] = 'pan' in view && w.renderer_screen_center?.(handle)
    ? new Float64Array(w.memory.buffer, w.xy_ptr(), 2) : [view.lng, view.lat];
  function point(inverse: number, x: number, y: number): [number, number] | null {
    if (brokenInstances.has(w)) throw new Error('The renderer crashed earlier');
    if (!w.screen_point(lng, lat, zoom, bearing, width, height, pixelRatio, weight, inverse, x, y)) return null;
    const pair = new Float64Array(w.memory.buffer, w.xy_ptr(), 2);
    return [pair[0], pair[1]];
  }
  return { project: (lng, lat) => point(0, lng, lat), unproject: (x, y) => point(1, x, y) };
}

function takeFeatureIndex(w: WasmExports, handle: number): FeatureIndex {
  const index = w.renderer_take_feature_index(handle);
  if (!index) throw new Error('Expected a feature index');
  return {
    query(request) {
      if (brokenInstances.has(w)) throw new Error('The renderer crashed earlier');
      const ok = withText(w, request, (ptr, len) => w.feature_index_query(index, ptr, len));
      const response = outputText(w);
      if (!ok) throw new Error(response);
      return response;
    },
    dispose() {
      if (!brokenInstances.has(w)) w.feature_index_free(index);
    },
  };
}

/** The core in WASM, with resources fetched once for overlapping renders. */
class WasmBackend implements Backend {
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
    this.loadGlyphs = loadGlyphs;
    this.overlapGlyphs = overlapGlyphs;
    this.ideographs = ideographs;
    this.module = module;
    this.instance = instance;
    this.wasm = wasm;
    this.style = style;
    this.snapshot = snapshot;
    if (overlapGlyphs && !loadGlyphs) this.glyphPattern = glyphPattern(snapshot.glyphs);
    this.reuseStyle = reuseStyle;
    this.loadResource = loadResource;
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
      const ok = retainedPtr ? run(retainedPtr, rgba.byteLength) : this.withBytes(rgba, run);
      check(this.wasm, ok);
      return withOutput(this.wasm, bytes => bytes.slice());
    });
  }

  private readCamera(ok: number): ReturnType<CameraMath['tileCamera']> {
    if (!ok) return null;
    const w = this.wasm;
    const [lng, worldY, zoom, width, height] = new Float64Array(w.memory.buffer, w.xy_ptr(), 5);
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
      const [width, height] = new Float64Array(w.memory.buffer, w.xy_ptr(), 2);
      return [width, height];
    });
  }

  cameraBbox(x: number, y: number, zoom: number, unit: number, width: number, height: number): CoreBox['bbox'] {
    return this.guardWasm(() => {
      const w = this.wasm;
      w.camera_bbox(x, y, zoom, unit, width, height);
      const [minX, minY, maxX, maxY] = new Float64Array(w.memory.buffer, w.xy_ptr(), 4);
      return [minX, minY, maxX, maxY];
    });
  }

  tileMatrix(projjson: string, grid: string, z: number, x: number, y: number) {
    return this.guardWasm(() => {
      const w = this.wasm;
      const ok = this.withText(projjson, (pp, pl) =>
        this.withText(grid, (gp, gl) => w.tile_matrix(pp, pl, gp, gl, z, x, y)));
      if (!ok) throw new RangeError(outputText(this.wasm));
      const [minX, minY, maxX, maxY, aspect, unit] = new Float64Array(w.memory.buffer, w.xy_ptr(), 6);
      return { bbox: [minX, minY, maxX, maxY] as CoreBox['bbox'], aspect, unit };
    });
  }

  private projectionHandle(key: string): number {
    const w = this.wasm;
    const previous = projections.get(w);
    if (previous?.key === key) return previous.handle;
    const handle = this.withText(key, (ptr, len) => w.projection_new(ptr, len));
    check(w, handle);
    if (previous) w.projection_free(previous.handle);
    projections.set(w, { key, handle });
    return handle;
  }

  forward(projjson: string, lng: number, lat: number): [x: number, y: number] {
    return this.guardWasm(() => {
      const w = this.wasm;
      w.projection_forward(this.projectionHandle(projjson), lng, lat);
      const [x, y] = new Float64Array(w.memory.buffer, w.xy_ptr(), 2);
      return [x, y] as [x: number, y: number];
    });
  }

  inverse(projjson: string, x: number, y: number): [lng: number, lat: number] | null {
    return this.guardWasm(() => {
      const w = this.wasm;
      if (!w.projection_inverse(this.projectionHandle(projjson), x, y)) return null;
      const [lng, lat] = new Float64Array(w.memory.buffer, w.xy_ptr(), 2);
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
      check(this.wasm, this.withText(json, (ptr, len) => this.wasm[method](ptr, len)));
    });
  }

  setStyle(json: string, snapshot: StyleSnapshot): void {
    this.guardWasm(() => {
      const w = this.wasm;
      const next = isLocalStyle(this.style) ? {json, glyphs: this.style.glyphs, key: Symbol()} : encoder.encode(json);
      const live = this.idleCore();
      if (live && next instanceof Uint8Array) {
        check(this.wasm, this.withBytes(next, (ptr, len) => w.renderer_set_style(live.handle, ptr, len)));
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
      if (this.overlapGlyphs && !this.loadGlyphs) this.glyphPattern = glyphPattern(snapshot.glyphs);
    });
  }

  editLayers(json: string, captured?: readonly StyleEdit[]): void {
    this.guardWasm(() => {
      const w = this.wasm;
      const bytes = encoder.encode(json);
      const live = this.idleCore();
      if (live) {
        check(this.wasm, this.withBytes(bytes, (ptr, len) => w.renderer_apply_layer_edits(live.handle, ptr, len)));
      } else {
        // Validate on a fresh core (with prior edits replayed) so invalid edits fail atomically.
        const core = this.createCore([0, 0, 0, 0, 256, 256, 1, 0, 0], new Map(), new Set());
        const { handle } = core;
        let keep = false;
        try {
          check(this.wasm, this.withBytes(bytes, (ptr, len) => w.renderer_apply_layer_edits(handle, ptr, len)));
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
    syncImages(core, images, (base, json, data) => {
      const result = this.withText(json, (ptr, len) => this.withBytes(data,
        (bytes, size) => this.wasm.renderer_sync_images(core.handle, base, ptr, len, bytes, size)));
      check(this.wasm, result >= 0);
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
    if (!('projjson' in view)) {
      if (view.pan && this.wasm.renderer_set_pixel_pan) {
        const { origin, dx, dy } = view.pan;
        return this.wasm.renderer_set_pixel_pan(handle, view.lng, view.lat, view.zoom, view.width, view.height,
          view.pixelRatio, ...origin, dx, dy);
      }
      return this.wasm.renderer_set_view(handle, ...viewArgs(view));
    }
    const { bbox, bearing, width, height, pixelRatio, margin, tiled } = view;
    const ok = this.withBytes(projjsonBytes ?? encoder.encode(view.projjson), (ptr, len) =>
      this.wasm.renderer_set_projected_view(handle, ptr, len, ...bbox, bearing, width, height, pixelRatio, margin, Number(tiled)));
    check(this.wasm, ok);
  }

  private setState(core: Core, state: CoreState) {
    const { handle } = core;
    if (core.lastGlobalState !== state.globalState) {
      const globalBytes = state.globalState !== null ? encoder.encode(state.globalState) : new Uint8Array();
      check(this.wasm, this.withBytes(globalBytes, (ptr, len) => this.wasm.renderer_set_global_state(handle, ptr, len)));
      core.lastGlobalState = state.globalState;
    }
    syncFeatureState(core, state.featureState, (base, json) => {
      const result = this.withText(json, (ptr, len) =>
        this.wasm.renderer_sync_feature_states?.(handle, base, ptr, len)
        ?? (this.wasm.renderer_set_feature_states(handle, ptr, len) ? 0 : -1));
      check(this.wasm, result >= 0);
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
    let prepared = false;
    try {
      const notify = !view.tiled && !source.length ? this.onInvalidate : undefined;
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
          check(this.wasm, this.withBytes(source, (ptr, len) => w.renderer_set_export_source(core.handle, ptr, len)));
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
        let loading: Promise<unknown>;
        if (overlap && (arrivals || (urls.length > 0 && total > 1))) {
          arrivals ??= new Arrivals((this.ttlMs === 0 ? 1 : 32) * 1024 * 1024,
            url => this.snapshot.isTileDocument(url));
          loading = arrivals.wait(urls, this.glyphPattern,
            (url, cache) => this.fetch(core, url, ticket, signal, cache),
            glyphRequests.length ? () => this.fetchGlyphBatches(core, glyphRequests, ticket, signal) : undefined);
        } else {
          if (round >= 32) throw new Error('Resource requests did not settle');
          const pending = urls.map((url) => this.fetch(core, url, ticket, signal));
          if (glyphRequests.length) pending.push(...this.fetchGlyphBatches(core, glyphRequests, ticket, signal));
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
      if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(w);
      if (prepared && !brokenInstances.has(w)) w.renderer_discard_base?.(core.handle, ticket);
      throw error;
    } finally {
      this.tickets.delete(ticket);
      if (!brokenInstances.has(w)) this.release(core);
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
    const waited = this.fetch(core, url, ticket, controller.signal);
    const entry = core.pending.get(url);
    if (entry) this.watch(core, entry, waited, { url, needed: true, controller }, url, notify, optional);
  }

  /** `key` names the download among this core's failures. */
  private watch(
    core: Core,
    entry: Download,
    waited: Promise<void>,
    subscription: Subscription,
    key: string,
    notify: () => void,
    optional: boolean,
  ): void {
    const subscriptions = core.subscriptions ??= new Map();
    subscriptions.set(entry, subscription);
    const current = () => !this.disposed && !core.retired && subscription.needed && !subscription.controller.signal.aborted;
    let redraw = true;
    void waited.then(() => { core.retries?.delete(key); }, error => {
      if (subscription.controller.signal.aborted) {
        redraw = false;
        return;
      }
      redraw = !optional;
      if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(this.wasm);
      if (this.disposed || core.retired) return;
      if (optional) this.postpone(core, key);
      if (!current()) return;
      if (this.onError) this.onError(error);
      else if (optional) console.error(error);
      else (core.backgroundErrors ??= new Map()).set(key, error);
    }).finally(() => {
      if (subscriptions.get(entry) === subscription) subscriptions.delete(entry);
      if (redraw && current()) notify();
    });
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
  private fetch(core: Core, url: string, ticket: number, signal?: AbortSignal, glyphs?: Arrivals): Promise<void> {
    throwIfAborted(signal);
    let entry = core.pending.get(url);
    if (entry) {
      join(entry, core, ticket);
    } else {
      const w = this.wasm;
      const controller = new AbortController();
      const waiters = new Map([[core, ticket]]);
      const created: PendingRequest = { waiters, controller, liveWaiters: 1, request: Promise.resolve() };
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
      }).finally(() => {
        if (core.pending.get(url) === created) core.pending.delete(url);
      });
      // Prevent unhandled rejections if all waiters detach via AbortSignal before settlement.
      created.request.catch(() => {});
      core.pending.set(url, created);
      entry = created;
    }
    if (glyphs) (entry.glyphWaiters ??= new Set()).add(glyphs);
    return waitFor(entry, signal, () => {
      // An abort handler can start another draw before the loader settles.
      if (core.pending.get(url) === entry) core.pending.delete(url);
    });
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
      join(batch, core, ticket);
      const waited = waitFor(batch, controller.signal, () => core.pendingGlyphs.delete(batch));
      this.watch(core, batch, waited, { glyphFonts: fonts, needed: true, controller }, key, notify, optional);
    }
  }

  // Deduplicate in-flight code points across overlapping renders, delivering each batch with the
  // exact code points it requested so concurrent renders cannot lose or misattribute glyphs.
  private fetchGlyphBatches(core: Core, requests: GlyphRequest[], ticket: number, signal?: AbortSignal): Promise<void>[] {
    throwIfAborted(signal);
    const batches = this.acquireGlyphBatches(core, requests);
    for (const batch of batches) join(batch, core, ticket);
    return batches.map(batch => waitFor(batch, signal, () => core.pendingGlyphs.delete(batch)));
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
      }).finally(() => {
        core.pendingGlyphs.delete(created);
      });
      created.request.catch(() => {});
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
      handle = this.withBytes(style, (ptr, len) => create(ptr, len, ...args));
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
      if (editsJson) check(w, this.withText(editsJson, (ptr, len) => this.wasm.renderer_apply_layer_edits(handle, ptr, len)));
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

  private withText<T>(text: string, call: (ptr: number, len: number) => T): T {
    return withText(this.wasm, text, call);
  }

  private withBytes<T>(bytes: Uint8Array, call: (ptr: number, len: number) => T): T {
    return withBytes(this.wasm, bytes, call);
  }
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

  /** Whether the last completed view needs another render to advance symbol or raster fades. */
  get isFading(): boolean { return this.backend.isFading; }

  /** Whether the last rendered view was missing resources. */
  get isLoading(): boolean { return this.backend.isLoading; }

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
  style: StyleSpecification, options: InitOptions, queryable = false, onArrival?: () => void, reusePixelBuffer = false,
  retryPolicy: RetryPolicy = 'backoff',
): Promise<WasmBackend> {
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
  const sourceFilters = sourceFiltersJson(options);
  const prepared = styleJson(style, sourceFilters);
  const snapshot = new StyleSnapshot(style);
  const reuseStyle = shared ? shared.reuseStyle && options.cache?.reuseStyle !== false : !!options.cache?.reuseStyle;
  const input = options.localGlyphs?.length
    ? {json: prepared, glyphs: packGlyphs(options.localGlyphs), key: Symbol()}
    : reuseStyle ? prepared : encoder.encode(prepared);
  const instance = ttlMs === 0 ? sharedWasm(options.wasm) : loadWasm(options.wasm);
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
  if (isLocalStyle(input) && (!wasm.style_compile_with_local_glyphs || !wasm.renderer_set_compiled_style)) {
    throw new Error('Local glyphs require a WASM build with font-faces');
  }
  const ideographs = family && canDrawIdeographs()
    ? { font: { family, lang: options.localIdeographLang ?? defaultLang() }, glyphs: await loadIdeographs() }
    : undefined;
  return new WasmBackend(
    options.wasm, instance, wasm, input, snapshot, reuseStyle, loadResource, ttlMs, tiles, duration, queryable,
    cacheClock(options), decoder === 'wasm' ? undefined : new HostImages(decoder === 'host'), options.onInvalidate, options.onError, onArrival,
    shared, options.loadGlyphs, options.cache?.reuseSprites, options.overlapGlyphs,
    ideographs, sourceFilters, reusePixelBuffer, options.onResourceError, retryPolicy,
  );
}

/** How a progressive session handles failed background downloads. */
export type RetryPolicy = 'backoff' | 'manual';

/** Options for a declarative map session. */
export type SessionOptions = Omit<InitOptions, 'onInvalidate' | 'onError'> & SnapshotOptions & {
  /** Draw what has loaded and notify subscribers when more arrives. Set it to `false` for a single
   * complete picture, such as an export: `render()` then waits for every resource. Defaults to `true`
   * with the default cache, and to `false` with `cache.ttlMs: 0` or a `cache.tiles` other than `"lru"`. */
  progressive?: boolean;
  /** Receive a failed download in progressive mode. Defaults to `console.error`. The session keeps
   * drawing the resources it has. With `retryPolicy: 'backoff'` (default), later renders request a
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
  } = options;
  if (typeof reusePixelBuffer !== 'boolean') throw new TypeError('reusePixelBuffer must be a boolean');
  if (retryPolicy !== 'backoff' && retryPolicy !== 'manual') throw new TypeError("retryPolicy must be 'backoff' or 'manual'");
  return createSession(async (style, invalidate) => {
    const progressive = options.progressive ?? (cacheTtl(options) > 0 && cacheTiles(options) === 'lru');
    return createBackend(
      style, { ...options, onInvalidate: progressive ? invalidate : undefined, onError, onResourceError }, queryable, invalidate,
      reusePixelBuffer, retryPolicy,
    );
  }, options, !!(options.cache?.shared || options.cache?.reuseStyle));
}
