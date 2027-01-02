import {
  type CoreBox, type CoreView, type ProjectionMath, type FeatureIndex, mercatorY, pixelSize, type ReadonlyView, type ScreenCamera, type View,
} from './api.ts';
import { constrainY, worldSize } from './camera.ts';
import type { GlyphRequest, LocalGlyph } from './index.ts';
import { type CacheExports, Styles } from './shared-cache.ts';
import {
  brokenInstances, check, createWasmMemory, decoder, encoder, type MemoryExports, numericOutput, outputText, withBytes, withOutput, withText,
} from './wasm-memory.ts';
import { markWordStarts } from './words.ts';

export interface WasmExports extends CacheExports, MemoryExports {
  init_memory_limit?(bytes: number): number;
  out_update?(): number;
  /** A `fixed` style compiles faster but rejects layer edits. Older builds ignore the flag. */
  style_compile(ptr: number, len: number, fixed?: number): number;
  validate_overlay(ptr: number, len: number): number;
  validate_style(ptr: number, len: number): number;
  style_compile_with_local_glyphs?(ptr: number, len: number, glyphs: number, size: number): number;
  renderer_set_compiled_style?(handle: number, style: number): number;
  renderer_from_style(style: number, ...view: ViewArgs): number;
  renderer_new(stylePtr: number, styleLen: number, ...args: [...ViewArgs, fixed?: number]): number;
  renderer_new_checked?: WasmExports['renderer_new'];
  renderer_set_pitch?(handle: number, pitch: number): number;
  renderer_set_roll?(handle: number, roll: number): number;
  renderer_set_view(handle: number, ...view: ViewArgs): number | void;
  renderer_set_pixel_pan?(handle: number, lng: number, lat: number, zoom: number, width: number, height: number,
    pixelRatio: number, originLng: number, originLat: number, dx: number, dy: number): number | void;
  renderer_screen_camera(handle: number): number;
  renderer_screen_center?(handle: number): number;
  renderer_enable_feature_queries(handle: number): void;
  renderer_take_feature_index(handle: number): number;
  feature_index_query(index: number, ptr: number, len: number): number;
  feature_index_free(index: number): void;
  screen_point(lng: number, lat: number, zoom: number, bearing: number, width: number, height: number,
    pixelRatio: number, weight: number, inverse: number, x: number, y: number): number;
  /** Missing in older modules. */
  renderer_claim_output?(handle: number, width: number, height: number, pixelRatio: number): void;
  renderer_set_projected_view(handle: number, projjsonPtr: number, projjsonLen: number, minX: number, minY: number, maxX: number, maxY: number, bearing: number, width: number, height: number, pixelRatio: number, margin: number, tiled: number): number;
  renderer_reuse_projected_views?(handle: number, enabled: number): void;
  renderer_set_ticket(handle: number, ticket: number): void;
  renderer_end_ticket(handle: number, ticket: number): void;
  renderer_trim_tiles(handle: number, keepParent: number): void;
  renderer_set_keep_buckets(handle: number, keep: number): void;
  renderer_set_glyph_cache(handle: number, cache: number): void;
  renderer_set_sprite_cache(handle: number, cache: number): void;
  renderer_set_external_glyphs?(handle: number, enabled: number): void;
  renderer_set_local_ideographs?(handle: number, enabled: number): void;
  renderer_set_gl_js_line_breaks?(handle: number, enabled: number): void;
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
  renderer_render_frame?(handle: number, oldest: number, time: number): number;
  renderer_batch?(handle: number, ptr: number, len: number): number;
  renderer_gpu_reset?(handle: number): void;
  renderer_gpu_frame_ms?(handle: number, pitch: number, oldest: number, nowMs: number, symbolFadeDuration: number): number;
  renderer_render_frame_ms?(handle: number, oldest: number, nowMs: number, symbolFadeDuration: number): number;
  renderInterruptible?(flag: Int32Array, handle: number, oldest: number, nowMs: number, duration: number): number;
  renderer_attributions?(handle: number): number | void;
  renderer_take_failures?(handle: number): number;
  renderer_render?(handle: number, oldest: number): number;
  renderer_render_still?(handle: number, oldest: number, quality: number): number;
  renderer_set_export_source?(handle: number, ptr: number, len: number): number;
  renderer_set_global_state(handle: number, ptr: number, len: number): number;
  renderer_set_feature_states(handle: number, ptr: number, len: number): number;
  renderer_sync_feature_states?(handle: number, base: number, ptr: number, len: number): number;
  renderer_set_style(handle: number, ptr: number, len: number): number;
  renderer_apply_layer_edits(handle: number, ptr: number, len: number): number;
  renderer_sync_images(handle: number, base: number, ptr: number, len: number, dataPtr: number, dataLen: number): number;
  renderer_export_tile?(handle: number, oldest: number): number;
  encode_png(ptr: number, len: number, width: number, height: number): number;
  encode_webp?(ptr: number, len: number, width: number, height: number): number;
  encode_webp_lossy?(ptr: number, len: number, width: number, height: number, quality: number): number;
  encode_jpeg?(ptr: number, len: number, width: number, height: number, quality: number): number;
  renderer_retained_rgba?(handle: number, width: number, height: number): number;
  renderer_free(handle: number): void;
  renderer_free_keep_output?(handle: number): void;
  projection_new(ptr: number, len: number): number;
  projection_forward(handle: number, lng: number, lat: number): number;
  projection_inverse(handle: number, x: number, y: number): number;
  projection_free(handle: number): void;
  tile_camera(z: number, x: number, y: number, size: number): number;
  fit_lng_lat(west: number, south: number, east: number, north: number, size: number): number;
  fit_size(dx: number, dy: number, size: number): void;
  camera_bbox(x: number, y: number, zoom: number, unit: number, width: number, height: number): void;
  tile_matrix(projjsonPtr: number, projjsonLen: number, gridPtr: number, gridLen: number, z: number, x: number, y: number): number;
}

export type PixelPan = { origin: View['center']; dx: number; dy: number };

// Always measure from the gesture start. Dropped frames and fractional DPR must
// not accumulate rounding errors. Rust validates the result against its camera.
export function panView(view: CoreView, start: ReadonlyView): CoreView & { pan?: PixelPan } {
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
export type ViewArgs = [lng: number, lat: number, zoom: number, bearing: number, width: number, height: number, pixelRatio: number, margin: number, tiled: number];

// Bound the lifetime of a zero-TTL core even under continuous traffic.
export const OVERLAP_RENDERS = 16;
export const MAX_RETRY_MS = 60_000;

/** The bundled module, compiled once. */
let bundled: Promise<WebAssembly.Module> | undefined;

export async function compileWasm(url: string): Promise<WebAssembly.Module> {
  const response = await fetch(url);
  if (!response.ok) {
    await response.body?.cancel();
    if (response.status === 404) throw new Error(`WASM not found: ${url}`);
    throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
  }
  if (response.headers.get('content-type') === 'application/wasm' && WebAssembly.compileStreaming) {
    return WebAssembly.compileStreaming(response);
  }
  return WebAssembly.compile(await response.arrayBuffer());
}

export async function loadWasm(module: WebAssembly.Module | undefined, limit: number): Promise<WasmExports> {
  if (!module) {
    // Vite bundles this asset for browsers. Workers supply their imported module and
    // never fetch or compile WASM at runtime. Fetched directly: `loadResource` serves the style.
    if (!bundled) {
      const url = new URL('../wasm/ml2drender_wasm.wasm', import.meta.url).href;
      bundled = compileWasm(url);
      // A failed load is retried by the next call.
      bundled.catch(() => { bundled = undefined; });
    }
    module = await bundled;
  }
  let flag: Int32Array | undefined;
  const memory = limit ? createWasmMemory(module, limit) : undefined;
  const instance = await WebAssembly.instantiate(module, {
    env: memory ? { memory } : {},
    ml2drender: {
      interrupted: () => flag ? Atomics.load(flag, 0) : 0,
      word_starts: (ptr: number, len: number) => markWordStarts(new Uint16Array(wasm.memory.buffer, ptr >>> 0, len)),
    },
  });
  const wasm = instance.exports as unknown as WasmExports;
  if (memory && (wasm.memory !== memory || !wasm.init_memory_limit?.(limit))) {
    throw new Error('This WASM build could not initialize memoryLimit');
  }
  const render = instance.exports.renderer_render_interruptible;
  if (typeof render !== 'function') return wasm;
  return {
    ...wasm,
    renderInterruptible(current, ...args) {
      // Only the synchronous call may observe this draw's flag. Other
      // renderers can share the instance between calls.
      flag = current;
      try { return render(...args); } finally { flag = undefined; }
    },
  };
}

export function readGlyphNeeds(w: WasmExports, count: number): GlyphRequest[] {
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

export function packCodepoints(codepoints: readonly number[]): Uint8Array {
  const bytes = new Uint8Array(codepoints.length * 4);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < codepoints.length; i++) view.setUint32(i * 4, codepoints[i]!, true);
  return bytes;
}

// Only the WOFF2 decoder can consume parts directly. Other formats would
// keep both the transfer buffer and a reassembled copy in WASM memory.
export const PART_BYTES = 1 << 20;
export const WOFF2_SIGNATURE = 0x774f4632; // wOF2

// Each local font snapshot has its own cache key. Never share the result of
// is-supported-script or a label bucket between two different font tables.
export interface LocalStyle { json: string; glyphs: Uint8Array; key: symbol }

/** A caller-owned compiled style handle living in `wasm`, with prepared input for dedicated instances. */
export interface CompiledStyleRef {
  readonly wasm: WasmExports;
  readonly handle: number;
  readonly input: Uint8Array | LocalStyle;
  readonly disposed: boolean;
}

export type StyleInput = string | Uint8Array | LocalStyle | CompiledStyleRef;

export function isLocalStyle(style: StyleInput): style is LocalStyle {
  return typeof style !== 'string' && 'glyphs' in style;
}

export function isCompiledStyleRef(style: StyleInput): style is CompiledStyleRef {
  return typeof style !== 'string' && 'handle' in style;
}

export function packGlyphs(glyphs: readonly LocalGlyph[]): Uint8Array {
  const records = glyphs.map(g => ({ stack: encoder.encode(g.stack), text: encoder.encode(g.text), glyph: g }));
  const total = records.reduce((n, { stack, text, glyph }) => n + 52 + stack.length + text.length + glyph.data.length, 0);
  if (total > 0xffffffff) throw new RangeError('Local glyph table is too large');
  const bytes = new Uint8Array(total);
  const view = new DataView(bytes.buffer);
  let offset = 0;
  for (const { stack, text, glyph: { metrics: m, data } } of records) {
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
export const styles = new WeakMap<WasmExports, Styles>();

export function compileHandle(w: WasmExports, style: string | Uint8Array | LocalStyle, fixed = false): number {
  const handle = isLocalStyle(style)
    ? withText(w, style.json, (ptr, len) =>
        withBytes(w, style.glyphs, (p, n) => w.style_compile_with_local_glyphs!(ptr, len, p, n)))
    : withBytes(w, typeof style === 'string' ? encoder.encode(style) : style, (ptr, len) => w.style_compile(ptr, len, +fixed));
  check(w, handle);
  return handle;
}

// Look up the handle immediately before renderer_from_style, with no await in
// between. A MapRenderer can outlive any number of evictions.
export function cachedStyle(
  w: WasmExports, style: string | LocalStyle, layers: number, scope?: Styles, fixed = false,
): number | undefined {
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
    // Independent images and sessions can share this cache. Only an editable style serves both.
    if (fixed || !hit.fixed) {
      cache.set(id, hit);
      return hit.handle;
    }
    w.style_free(hit.handle);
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
  const handle = compileHandle(w, style, fixed);
  cache.set(id, { handle, bytes, fixed });
  return handle;
}

/**
 * One WASM instance per module and memory limit, shared by renderers that keep
 * nothing between renders (`ttlMs` 0): memory freed by one render is reused by the next. (WASM memory never shrinks, and an instance per renderer holds its own until collected;
 * on Cloudflare Workers all of it counts towards the isolate's 128 MB.) A renderer that keeps
 * resources gets its own instance, which goes with it.
 */
type InstanceMap = Map<number, Promise<WasmExports>>;
const instances = new WeakMap<WebAssembly.Module, InstanceMap>();
const bundledInstances: InstanceMap = new Map();
// One handle per instance, including when callers discard zero-TTL renderers
// without disposing them. The handle is used only in synchronous calls.
export const projections = new WeakMap<WasmExports, { key: string; handle: number }>();

/** Only retain the Wasm instance. A presented camera can outlive its renderer. */
export function wasmCoordinates(w: WasmExports): Pick<ProjectionMath, 'forward' | 'inverse'> {
  function projection(key: string) {
    const previous = projections.get(w);
    if (previous?.key === key) return previous.handle;
    const handle = withText(w, key, (ptr, len) => w.projection_new(ptr, len));
    check(w, handle);
    if (previous) w.projection_free(previous.handle);
    projections.set(w, { key, handle });
    return handle;
  }
  return {
    forward(key, lng, lat) {
      w.projection_forward(projection(key), lng, lat);
      const [x, y] = numericOutput(w, 2);
      return [x, y];
    },
    inverse(key, x, y) {
      if (!w.projection_inverse(projection(key), x, y)) return null;
      const [lng, lat] = numericOutput(w, 2);
      return [lng, lat];
    },
  };
}

export function sharedWasm(module: WebAssembly.Module | undefined, limit: number): Promise<WasmExports> {
  let byLimit = module ? instances.get(module) : bundledInstances;
  if (!byLimit) {
    byLimit = new Map();
    instances.set(module!, byLimit);
  }
  let instance = byLimit.get(limit);
  if (!instance) {
    const loading = loadWasm(module, limit);
    byLimit.set(limit, loading);
    // A failed load is retried by the next call.
    loading.catch(() => { if (byLimit.get(limit) === loading) byLimit.delete(limit); });
    instance = loading;
  }
  return instance;
}

/** Later loads get a new instance. */
export function discardInstance(module: WebAssembly.Module | undefined, instance: Promise<WasmExports>, w: WasmExports) {
  brokenInstances.add(w);
  styles.delete(w);
  const byLimit = module ? instances.get(module) : bundledInstances;
  if (byLimit) {
    for (const [limit, cached] of byLimit) if (cached === instance) byLimit.delete(limit);
  }
}

/** One allocation in 32-bit Wasm holds less than 2 GiB, at 4 bytes per pixel. */
const MAX_PIXELS = 2 ** 29 - 1;

/** Reject a picture that would crash the instance. The core has its own limit for projected views. */
export function assertDrawable(view: CoreView | CoreBox): void {
  const { width, height } = pixelSize(view);
  if ('projjson' in view || width * height <= MAX_PIXELS) return;
  throw new RangeError(`The image would be ${width} x ${height} device pixels. WebAssembly can draw at most ${MAX_PIXELS} pixels (about 23170 x 23170). Draw it in smaller parts`);
}

/** The arguments of `renderer_new` and `renderer_set_view` (the camera of a box is set by `setView`). */
export function viewArgs(view: CoreView | CoreBox): ViewArgs {
  const tiled = Number(view.tiled);
  // The initial camera of a box is replaced before the first `needs`.
  if ('projjson' in view) return [0, 0, 0, 0, view.width, view.height, view.pixelRatio, 0, tiled];
  return [view.lng, view.lat, view.zoom, view.bearing, view.width, view.height, view.pixelRatio, view.margin, tiled];
}

// Retain only the numeric view and stateless Wasm functions. The renderer
// handle can expire immediately after this render, even with the frame on screen.
export function screenCamera(w: WasmExports, handle: number, view: CoreView): ScreenCamera {
  if (!w.renderer_screen_camera(handle)) throw new Error('Expected a style camera');
  const [zoom, weight] = numericOutput(w, 2);
  const { bearing, width, height, pixelRatio } = view;
  // The requested view stays logical. Capture the actual center for picking
  // before another render can change this handle.
  const [lng, lat] = 'pan' in view && w.renderer_screen_center?.(handle)
    ? numericOutput(w, 2) : [view.lng, view.lat];
  function point(inverse: number, x: number, y: number): [number, number] | null {
    if (brokenInstances.has(w)) throw new Error('The renderer crashed earlier');
    if (!w.screen_point(lng, lat, zoom, bearing, width, height, pixelRatio, weight, inverse, x, y)) return null;
    const pair = numericOutput(w, 2);
    return [pair[0], pair[1]];
  }
  return {
    state: { lng, lat, zoom, bearing, width, height, pixelRatio, weight },
    project: (lng, lat) => point(0, lng, lat), unproject: (x, y) => point(1, x, y),
  };
}

export function takeFeatureIndex(w: WasmExports, handle: number): FeatureIndex {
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
