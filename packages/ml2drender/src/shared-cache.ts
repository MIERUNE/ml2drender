import type { GlyphRequest } from './index.ts';

/** Instance-local handles used by the Wasm binding. */
export interface CacheExports {
  glyph_cache_new(limit: number): number;
  glyph_cache_size(cache: number): number;
  glyph_cache_free(cache: number): void;
  glyph_cache_preload(cache: number, urlPtr: number, urlLen: number, fontPtr: number, fontLen: number, cpsPtr: number, cpsLen: number, dataPtr: number, dataLen: number): number;
  sprite_cache_new(limit: number): number;
  sprite_cache_size(cache: number): number;
  sprite_cache_free(cache: number): void;
  style_free(handle: number): void;
}

/** Per-instance limits for a cache created with `createCache`. */
export interface CacheOptions {
  /** Estimated bytes for up to four compiled styles per Wasm instance. Zero disables style reuse. Default 32 MiB. */
  styleBytes?: number;
  /** Estimated bytes for decoded glyphs per Wasm instance. Zero disables glyph sharing. Default 8 MiB. */
  glyphBytes?: number;
  /** Estimated bytes for decoded sprite sheets per Wasm instance. Zero disables sprite sharing. Default 8 MiB. */
  spriteBytes?: number;
  /** Discard the contents on the first use after this many milliseconds. Default 300,000. Infinity never expires. */
  maxAgeMs?: number;
}

interface Entry { handle: number; bytes: number }

/** @internal */
export class Styles {
  readonly limit: number;
  readonly entries = new Map<string | symbol, Entry>();

  constructor(limit = 32 << 20) {
    this.limit = limit;
  }

  get size() {
    let bytes = 0;
    for (const entry of this.entries.values()) bytes += entry.bytes;
    return bytes;
  }
}

interface Contents {
  styles: Styles;
  glyphs: number;
  sprites: number;
  since: number;
}

// A trap poisons the allocator. Keep this check independent of any renderer
// so the finalizer cannot retain a cache through a closure over its owner.
export const brokenInstances = new WeakSet<CacheExports>();

function release(w: CacheExports, contents: Contents) {
  if (brokenInstances.has(w)) return;
  for (const entry of contents.styles.entries.values()) w.style_free(entry.handle);
  // Detach the store. Renderers already waiting for I/O may still write to
  // their own copy, but late deliveries cannot repopulate a cleared cache.
  if (contents.glyphs) w.glyph_cache_free(contents.glyphs);
  if (contents.sprites) w.sprite_cache_free(contents.sprites);
}

function releaseAll(contents: Map<CacheExports, Contents>) {
  for (const [w, entry] of contents) release(w, entry);
  contents.clear();
}

const unreachable = typeof FinalizationRegistry === 'undefined' ? undefined
  : new FinalizationRegistry<Map<CacheExports, Contents>>(releaseAll);

function budget(name: string, bytes: number) {
  if (!Number.isSafeInteger(bytes) || bytes < 0 || bytes > 0xffffffff) {
    throw new RangeError(name + ' must be an integer from 0 to 4294967295');
  }
  return bytes;
}

/** A host-owned scope for compiled styles, decoded glyphs and sprite sheets. Create one with `createCache`. */
export interface SharedCache {
  /** Estimated bytes in all instances, excluding references kept by active renders. */
  readonly size: number;
  /**
   * Decode glyphs before a draw asks for them. `glyphs` is the style's `glyphs` URL. `request` has
   * the shape `loadGlyphs` receives, and `pbf` is the answer to it. Requested characters that the
   * PBF lacks are remembered as missing from the font, so do not pass a failed response. Other
   * glyphs in the PBF are ignored. Arabic text asks for presentation forms first: list them too,
   * or a font without them costs a request even when its letters are here.
   *
   * Resolves to false if some did not fit in `glyphBytes`; nothing is evicted for them. Decoding
   * blocks, so pass large sets in parts, the most useful characters first. `clear()` and
   * `maxAgeMs` also drop preloaded glyphs. Pass the same `wasm` as to `MapRenderer.init`.
   */
  preloadGlyphs(glyphs: string, request: GlyphRequest, pbf: Uint8Array, wasm?: WebAssembly.Module): Promise<boolean>;
  /** Forget all entries. In-flight draws can finish. Later draws start fresh. */
  clear(): void;
  /** Release all handles and close the cache permanently. Safe to repeat. */
  dispose(): void;
  /** Equivalent to `dispose()` at the end of a `using` scope. */
  [Symbol.dispose](): void;
}

type Preload = (cache: WasmCache, glyphs: string, request: GlyphRequest, pbf: Uint8Array, wasm?: WebAssembly.Module) => Promise<boolean>;

/** @internal */
export class WasmCache implements SharedCache {
  readonly #styleBytes: number;
  readonly #glyphBytes: number;
  readonly #spriteBytes: number;
  readonly #maxAgeMs: number;
  readonly #contents = new Map<CacheExports, Contents>();
  readonly #preload: Preload;
  #disposed = false;

  constructor({styleBytes = 32 << 20, glyphBytes = 8 << 20, spriteBytes = 8 << 20, maxAgeMs = 300_000}: CacheOptions = {}, preload: Preload) {
    this.#preload = preload;
    this.#styleBytes = budget('styleBytes', styleBytes);
    this.#glyphBytes = budget('glyphBytes', glyphBytes);
    this.#spriteBytes = budget('spriteBytes', spriteBytes);
    if (!(maxAgeMs >= 0)) throw new RangeError('maxAgeMs must be non-negative');
    this.#maxAgeMs = maxAgeMs;
    unreachable?.register(this, this.#contents, this);
  }

  get size(): number {
    let size = 0;
    for (const [w, entry] of this.#live()) {
      size += entry.styles.size;
      if (entry.glyphs) size += w.glyph_cache_size(entry.glyphs);
      if (entry.sprites) size += w.sprite_cache_size(entry.sprites);
    }
    return size;
  }

  preloadGlyphs(glyphs: string, request: GlyphRequest, pbf: Uint8Array, wasm?: WebAssembly.Module): Promise<boolean> {
    return this.#preload(this, glyphs, request, pbf, wasm);
  }

  clear(): void {
    releaseAll(this.#contents);
  }

  dispose(): void {
    if (this.#disposed) return;
    this.#disposed = true;
    unreachable?.unregister(this);
    this.clear();
  }

  [Symbol.dispose](): void { this.dispose(); }

  assertOpen(): void {
    if (this.#disposed) throw new Error('Shared cache is disposed');
  }

  get reuseStyle(): boolean {
    return this.#styleBytes > 0;
  }

  acquire(w: CacheExports, now: number): Contents {
    this.assertOpen();
    let entry = this.#live().get(w);
    if (entry && now - entry.since >= this.#maxAgeMs) {
      this.#contents.delete(w);
      release(w, entry);
      entry = undefined;
    }
    if (!entry) {
      const glyphs = this.#glyphBytes ? w.glyph_cache_new(this.#glyphBytes) : 0;
      if (this.#glyphBytes && !glyphs) throw new Error('Could not allocate a shared glyph cache');
      const sprites = this.#spriteBytes ? w.sprite_cache_new(this.#spriteBytes) : 0;
      if (this.#spriteBytes && !sprites) throw new Error('Could not allocate a shared sprite cache');
      entry = { styles: new Styles(this.#styleBytes), glyphs, sprites, since: now };
      this.#contents.set(w, entry);
    }
    return entry;
  }

  #live() {
    for (const w of this.#contents.keys()) if (brokenInstances.has(w)) this.#contents.delete(w);
    return this.#contents;
  }
}
