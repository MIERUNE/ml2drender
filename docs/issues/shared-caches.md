---
type: Issue
title: Shared caches for short-lived renderers
status: draft
---

# Shared caches for short-lived renderers

Can a renderer be discarded after each image without repeating style compilation, glyph downloads and sprite decoding? Try a bounded cache of prepared data that outlives the renderer and sits in the Wasm instance. **The core keeps what is ready to draw. The host keeps response bytes and decides when anything expires.**

## What happens today

A serverless tile host typically creates a renderer per request with `ttlMs: 0`. At `510948d`, only the compiled style can survive that renderer, and only when `cache.reuseStyle` is set.

| Data | Storage | Limit | Lifetime |
| --- | --- | --- | --- |
| Tiles and drawing buckets | `HashMap` with least-recently-used eviction | 8 tiles per source, plus tiles in use | Renderer |
| Glyphs | `HashMap` per font stack | None | Renderer |
| Sprite images | `HashMap` by name | None | Renderer |
| Compiled styles | JavaScript `Map` of Wasm handles | 4 styles | Wasm instance |

No limit counts bytes. The unbounded glyph and image maps are harmless while they disappear with the renderer, but not once they outlive it. A host that wants to avoid repeated glyph downloads has to split, merge and evict glyph PBFs inside `loadResource`.

## Preliminary measurements

These were taken with Wasm on a Mac at `510948d` using local fixtures. The scripts and raw samples are not in the repository, so use the numbers to order the work and measure again before deciding.

| Tokyo z14 tile, `ttlMs: 0` | Liberty (ms) | Americana (ms) |
| --- | ---: | ---: |
| Creating the renderer, without and with `reuseStyle` | 0.94 / 0.03 | 15.7 / 0.13 |
| `init` and draw, without and with `reuseStyle` | 9.2 / 7.8 | 34.5 / 16.9 |
| Decoding glyphs in one draw | 0.44 | 0.16 |
| Decoding sprites in one draw | 0.51 | 0.79 |

Style compilation is the largest repeated CPU cost, above all for a large style such as Americana (1.1 MB of JSON). Glyph and sprite decoding costs less than a millisecond. The case for caching them is to avoid requests. A draw of a 1536² Tokyo view needed 151 glyph ranges with Liberty and 231 with Americana. The timings exclude network delay.

## Proposed shape

```text
Wasm instance
├ shared cache: compiled styles, sprite images, glyphs
└ renderers, discarded after each image
     ↓ needs() reports only what the cache lacks
loadResource: response bytes, owned by the host
```

- **Explicit ownership.** The cache is an object passed to the renderer. The core has no global cache. A Wasm wrapper can create one per instance so that most users configure nothing.
- **Units that match reuse.** Store one glyph per font stack and character, and one image per sprite entry. The 256-character PBF range becomes a detail of the default source, in line with [ADR 0006](../decisions/0006-text-and-glyph-providers.md). Do not assume that a key is always one character, because `LocalGlyphs` works with grapheme clusters.
- **Known absence.** Remember that a font lacks a character only if that character was requested and the response succeeded. A failed request is not an absence. Arabic presentation forms rely on the difference when they fall back to the original letters.
- **Stable frames.** A renderer holds references to the entries it has resolved. Eviction or expiry between `needs()` and `render()` cannot make a ready frame incomplete or mix two versions of a resource.
- **Byte limits.** Wasm memory does not shrink, and Cloudflare Workers allow 128 MB per isolate. Start with about 8 MB for glyphs and images together. Count compiled styles separately by estimated size. Entries still held by a renderer can exceed the limit until it finishes.
- **Host-controlled expiry.** While an entry is cached, the host's HTTP cache is not consulted. The host therefore needs a lifetime setting that is separate from `ttlMs`, and a way to clear the cache. The core reads no clock. It receives the time or an instruction to discard, as [ADR 0001](../decisions/0001-pure-rust-sans-io-core.md) requires.
- **Same pixels.** A cache can change `needs()` and speed, never the image. Images added at runtime stay with their renderer.
- **Disposable contents.** After a Wasm trap, discard the cache with the instance and fetch again.

### Which renderers may share?

A URL alone is not a safe key. Two renderers in one instance can use different `loadResource` functions that return different bytes for the same URL, for example with different credentials. Comparing the functions is not enough either, because a host may create a new closure per request and would then never share.

Compiled styles depend only on the style JSON and can be shared regardless of the loader. For glyphs and images, share by default only between renderers using the built-in loader. With a custom loader, ask the host to name the scope or pass a cache object. The names below are placeholders.

```ts
const shared = createCache({ maxBytes: 8 << 20 });
await MapRenderer.init(style, { loadResource, cache: { ttlMs: 0, shared } });
```

### Custom caches

Keep `loadResource` as the place for custom storage. It is asynchronous, so it can use a key-value store or the Cache API, and `needs()` and `provide()` do not change. Pass the characters needed from a range as an optional argument so that a capable server can return only those. The core must then treat characters it did not request as unknown, even when they belong to a range it has received.

Do not add a replaceable storage interface to the core. Synchronous lookups cannot wait for external storage, a JavaScript call per glyph would add overhead, and the decoded representations would become public API.

## Choosing an implementation

Test builds for `wasm32-unknown-unknown` on 2026-12-26 gave these results.

| Crate | Wasm build | Fit |
| --- | --- | --- |
| `moka` 0.12.16 with `sync` | Fails without extra configuration of its `uuid` dependency | Designed for concurrent access. Reads a clock. |
| `mini-moka` 0.10.3 | Succeeds | Has a single-threaded cache, but the crate contains clock reads. |
| `quick_cache` 0.8.0 without default features | Succeeds | Has a single-threaded cache with a weight limit and no clock reads in that module. |
| `lru` 0.19.2 | Succeeds | Limits by entry count. Byte accounting would be ours. |

Lookup speed is unlikely to matter next to drawing. What matters is whether rare characters displace common ones in a small cache. Compare `quick_cache` with a plain least-recently-used map and keep the plain map if the difference is small. Tiles keep their current eviction because it must protect tiles used by renders in progress.

## Next checks

1. **Compiled styles.** Add a size estimate and a byte limit to the existing `reuseStyle` cache. Check peak memory with several large styles before considering it as a default.
2. **Glyphs.** Separate glyph storage from PBF parsing without changing output. Then share it and replay a sequence of distinct Tokyo and Berlin tiles with a new renderer per tile. Record requests, downloaded bytes, hit rate, draw time, peak Wasm memory and binary size for each eviction policy and several limits.
3. **Images.** Repeat with 1x and 2x sprites. Extend sharing only if it removes requests or measurable decoding.
4. **Correctness.** Compare RGBA with a fresh, uncached renderer for overlapping renders, eviction between `needs()` and `render()`, expired entries, failed and missing glyphs, partial responses and two loaders returning different bytes for one URL.

Stop at compiled styles if glyph sharing does not reduce requests on realistic tile sequences, or if its memory cost leaves too little room for dense tiles in a 128 MB isolate.
