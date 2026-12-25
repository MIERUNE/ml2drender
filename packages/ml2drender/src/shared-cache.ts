/** The WASM functions of a glyph cache. */
export interface GlyphCacheExports {
  glyph_cache_new(limit: number): number;
  glyph_cache_clear(cache: number): void;
  glyph_cache_size(cache: number): number;
  glyph_cache_free(cache: number): void;
}

export interface CacheOptions {
  /** Approximate size in bytes. Default: 8 MiB. */
  maxBytes?: number;
  /** Drop the contents this many milliseconds after they started being kept. `Infinity` never does.
   * Default: 300 000 (5 minutes). Meanwhile the loader is not asked again, so its own expiry
   * does not apply. */
  maxAgeMs?: number;
}

interface Contents { handle: number; since: number; broken: () => boolean }

// A dropped cache would otherwise hold its glyphs as long as the shared instance lives.
const unreachable = typeof FinalizationRegistry === 'undefined' ? undefined
  : new FinalizationRegistry<Map<GlyphCacheExports, Contents>>(contents => {
    for (const [w, { handle, broken }] of contents) if (!broken()) w.glyph_cache_free(handle);
  });

/** Decoded glyphs shared by renderers with `cache.ttlMs: 0`. Create it once with `createCache`,
 * not per request. */
export class SharedCache {
  readonly #limit: number;
  readonly #maxAgeMs: number;
  // One per WASM instance: a trap or another module starts a new one.
  readonly #contents = new Map<GlyphCacheExports, Contents>();

  /** @internal */
  constructor({ maxBytes = 8 << 20, maxAgeMs = 300_000 }: CacheOptions = {}) {
    if (!Number.isSafeInteger(maxBytes) || maxBytes < 0 || maxBytes > 0xffffffff) {
      throw new RangeError('maxBytes must be an integer from 0 to 4294967295');
    }
    if (!(maxAgeMs >= 0)) throw new RangeError('maxAgeMs must be non-negative');
    this.#limit = maxBytes;
    this.#maxAgeMs = maxAgeMs;
    unreachable?.register(this, this.#contents);
  }

  /** Approximate size of the contents in bytes. */
  get size(): number {
    let size = 0;
    for (const [w, { handle }] of this.#live()) size += w.glyph_cache_size(handle);
    return size;
  }

  /** Forget the contents. Renders in progress keep what they have used. */
  clear(): void {
    for (const [w, { handle }] of this.#live()) w.glyph_cache_clear(handle);
  }

  /** The handle in `w`, emptied when too old.
   * @internal */
  handle(w: GlyphCacheExports, now: number, broken: () => boolean): number {
    let contents = this.#live().get(w);
    if (!contents) {
      contents = { handle: w.glyph_cache_new(this.#limit), since: now, broken };
      this.#contents.set(w, contents);
    } else if (now - contents.since >= this.#maxAgeMs) {
      w.glyph_cache_clear(contents.handle);
      contents.since = now;
    }
    return contents.handle;
  }

  #live(): Map<GlyphCacheExports, Contents> {
    for (const [w, { broken }] of this.#contents) if (broken()) this.#contents.delete(w);
    return this.#contents;
  }
}

/**
 * A cache of decoded glyphs for renderers with `cache.ttlMs: 0`, given to `MapRenderer.init` as
 * `cache.shared`. Renderers with the default `loadResource` already share one. With a loader of
 * your own, share a cache only between renderers whose loaders return the same bytes for a URL:
 * use separate caches when they differ, for example by tenant or credentials.
 */
export function createCache(options?: CacheOptions): SharedCache {
  return new SharedCache(options);
}
