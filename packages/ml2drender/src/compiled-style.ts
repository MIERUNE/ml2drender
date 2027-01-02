import {
  type InitOptions as CommonInitOptions, prepareStyle, sourceFiltersJson, type StyleSnapshot, type StyleSpecification,
} from './api.ts';
import type { LocalGlyph } from './index.ts';
import {
  compileHandle, type CompiledStyleRef, isLocalStyle, packGlyphs, sharedWasm,
} from './wasm-bridge.ts';
import { brokenInstances, encoder, wasmLimit } from './wasm-memory.ts';

/** Options for {@link CompiledStyle.compile}. */
export interface CompileStyleOptions {
  /** Filters of vector and GeoJSON sources by source ID, baked into the compiled style. */
  sourceFilters?: CommonInitOptions['sourceFilters'];
  /** Precompiled WASM (required on Cloudflare Workers). Defaults to the bundled asset in browsers. */
  wasm?: WebAssembly.Module;
  /** Maximum linear memory per Wasm instance, in bytes. Defaults to 128 MiB. */
  memoryLimit?: number;
  /** Snapshot local graphemes at compile time. Requires a font-faces build. */
  localGlyphs?: readonly LocalGlyph[];
}

export interface CompiledStyleState extends CompiledStyleRef {
  readonly module: WebAssembly.Module | undefined;
  readonly limit: number;
  readonly snapshot: StyleSnapshot;
  readonly sourceFilters?: string;
  disposed: boolean;
}

const states = new WeakMap<CompiledStyle, CompiledStyleState>();

const unreachable = typeof FinalizationRegistry === 'undefined' ? undefined
  : new FinalizationRegistry<CompiledStyleState>(state => {
      if (!state.disposed && !brokenInstances.has(state.wasm)) state.wasm.style_free(state.handle);
      state.disposed = true;
    });

/** @internal */
export function readCompiledStyle(style: CompiledStyle): CompiledStyleState {
  const state = states.get(style);
  if (!state) throw new TypeError('Invalid CompiledStyle');
  return state;
}

/**
 * A MapLibre style parsed and compiled once for reuse across {@link MapRenderer} instances.
 *
 * Pass a `CompiledStyle` to `MapRenderer.init(compiled, options)` to reuse the compiled style across
 * zero-TTL renderers sharing the same Wasm instance (`cache: { ttlMs: 0 }`) without recompiling or
 * evicting from a bounded cache. Renderers with a positive TTL use a dedicated Wasm instance and still
 * skip JavaScript style preparation. Call `dispose()` (or use `using`) once no more renderers need to
 * open new cores from this style; renders already in progress keep their own references.
 */
export class CompiledStyle {
  private constructor(state: CompiledStyleState) {
    states.set(this, state);
    unreachable?.register(this, state, this);
  }

  /** Parse and compile a style for reuse across renderers. */
  static async compile(style: StyleSpecification, options: CompileStyleOptions = {}): Promise<CompiledStyle> {
    const sourceFilters = sourceFiltersJson(options);
    const [prepared, snapshot] = prepareStyle(style, sourceFilters);
    const module = options.wasm;
    const limit = wasmLimit(module, options.memoryLimit);
    const input = options.localGlyphs?.length
      ? { json: prepared, glyphs: packGlyphs(options.localGlyphs), key: Symbol() }
      : encoder.encode(prepared);
    const wasm = await sharedWasm(module, limit);
    if (isLocalStyle(input) && (!wasm.style_compile_with_local_glyphs || !wasm.renderer_set_compiled_style)) {
      throw new Error('Local glyphs require a WASM build with font-faces');
    }
    const handle = compileHandle(wasm, input, true);
    return new CompiledStyle({
      wasm, module, limit, handle, input, snapshot, sourceFilters, disposed: false,
    });
  }

  /** Release the compiled style handle immediately instead of waiting for garbage collection. Safe to repeat. */
  dispose(): void {
    const state = states.get(this);
    if (!state || state.disposed) return;
    state.disposed = true;
    unreachable?.unregister(this);
    if (!brokenInstances.has(state.wasm)) state.wasm.style_free(state.handle);
  }

  /** Equivalent to `dispose()` at the end of a `using` scope. */
  [Symbol.dispose](): void { this.dispose(); }
}
