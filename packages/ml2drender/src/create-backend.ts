import {
  cacheClock, cacheTiles, cacheTtl, fetchResource, glJsLineBreaks, prepareStyle, sourceFiltersJson, type StyleSnapshot, type StyleSpecification,
} from './api.ts';
import { CompiledStyle, readCompiledStyle } from './compiled-style.ts';
import { HostImages } from './host-images.ts';
import { canDrawIdeographs, defaultLang, loadIdeographs } from './ideographs.ts';
import type { InitOptions } from './index.ts';
import { WasmCache } from './shared-cache.ts';
import { type BackendSettings, WasmBackend } from './wasm-backend.ts';
import { isLocalStyle, loadWasm, packGlyphs, sharedWasm, type StyleInput } from './wasm-bridge.ts';
import { encoder, wasmLimit } from './wasm-memory.ts';

/** What independent images do without. `onArrival` marks a session. */
export type FrameSettings = Partial<Pick<BackendSettings,
  'queryable' | 'reusePixelBuffer' | 'retryPolicy' | 'onArrival' | 'onInvalidate' | 'onError' | 'painter' | 'cpuFallback'>> & { symbolFadeDuration?: number };

/** `frames` draws a changing view: a session's, or that of the demo's renderer (`internal/continuous.ts`).
 * Without it the backend draws independent images and its layers cannot be edited. */
export async function createBackend(
  style: StyleSpecification | CompiledStyle, options: InitOptions,
  frames?: FrameSettings,
): Promise<WasmBackend> {
  const {
    queryable = false, reusePixelBuffer = false, retryPolicy = 'backoff', onArrival, onInvalidate, onError, symbolFadeDuration = 0,
    painter, cpuFallback,
  } = frames ?? {};
  const shared = options.cache?.shared;
  if (shared !== undefined && !(shared instanceof WasmCache)) throw new TypeError('Use createCache() for cache.shared');
  const ttlMs = cacheTtl(options, shared ? 0 : undefined);
  const tiles = cacheTiles(options);
  if (onInvalidate && (!ttlMs || tiles !== 'lru')) {
    throw new RangeError('Progressive drawing requires a positive cache.ttlMs and LRU tile retention');
  }
  if (!Number.isFinite(symbolFadeDuration) || symbolFadeDuration < 0) throw new RangeError('symbolFadeDuration must be finite and non-negative');
  if (symbolFadeDuration && !ttlMs) throw new RangeError('symbolFadeDuration requires a positive cache.ttlMs');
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
  // Renderers that keep resources have a WASM instance of their own.
  if (shared && ttlMs) throw new RangeError('cache.shared requires cache.ttlMs: 0');
  const glJsBreaks = glJsLineBreaks(options);
  let module: WebAssembly.Module | undefined;
  let limit: number;
  let sourceFilters: string | undefined;
  let snapshot: StyleSnapshot;
  let input: StyleInput;
  let styleJson: string | undefined;
  const reuseStyle = shared ? shared.reuseStyle && options.cache?.reuseStyle !== false : !!options.cache?.reuseStyle;
  if (style instanceof CompiledStyle) {
    if (options.sourceFilters !== undefined) {
      throw new TypeError('Pass sourceFilters to CompiledStyle.compile instead of MapRenderer.init');
    }
    if (options.localGlyphs !== undefined) {
      throw new TypeError('Pass localGlyphs to CompiledStyle.compile instead of MapRenderer.init');
    }
    const state = readCompiledStyle(style);
    if (state.disposed) throw new Error('CompiledStyle has been disposed');
    if (options.wasm !== undefined && options.wasm !== state.module) {
      throw new TypeError('MapRenderer.init wasm module must match CompiledStyle.compile');
    }
    if (options.memoryLimit !== undefined && wasmLimit(state.module, options.memoryLimit) !== state.limit) {
      throw new RangeError('MapRenderer.init memoryLimit must match CompiledStyle.compile');
    }
    module = state.module;
    limit = state.limit;
    sourceFilters = state.sourceFilters;
    snapshot = state.snapshot;
    input = state;
  } else {
    module = options.wasm;
    limit = wasmLimit(module, options.memoryLimit);
    sourceFilters = sourceFiltersJson(options);
    const [prepared, preparedSnapshot] = prepareStyle(style, sourceFilters, onArrival ? 'session' : undefined);
    snapshot = preparedSnapshot;
    styleJson = prepared;
    input = options.localGlyphs?.length
      ? { json: prepared, glyphs: packGlyphs(options.localGlyphs), key: Symbol() }
      : reuseStyle ? prepared : encoder.encode(prepared);
  }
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
    overlapGlyphs: options.overlapGlyphs,
    ideographs,
    glJsBreaks,
    hostImages: decoder === 'wasm' ? undefined : new HostImages(decoder === 'host'),
    ttlMs,
    tiles,
    clock: cacheClock(options),
    shared,
    reuseStyle,
    reuseSprites: options.cache?.reuseSprites ?? true,
    fadeDuration: symbolFadeDuration,
    queryable,
    reusePixelBuffer,
    onInvalidate,
    onError,
    onResourceError: options.onResourceError,
    retryPolicy,
    onArrival,
    painter,
    cpuFallback,
    fixed: !frames,
  }, wasm, input, snapshot, sourceFilters, styleJson);
}
