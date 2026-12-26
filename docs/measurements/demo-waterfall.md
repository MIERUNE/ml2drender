---
type: Measurement
title: Tile latency with elevation and warm glyphs
status: draft
---

# Tile latency with elevation and warm glyphs

A point label needs a vector tile before the host knows which glyph to load. Elevation data can arrive independently. In this synthetic Wasm replay, starting glyph loading as soon as the point arrived saved about 35 ms when a DEM was still in flight. With just the vector tile, only a decoded glyph cache hit removed the glyph wait.

## Replay

The [offline replay](demo-waterfall.ts) uses the Wasm binding with [glyph overlap](glyph-waterfall.md). Run it with Node 24.22.1 and a matching Wasm build. Use a new output path on each run.

```sh
node docs/measurements/demo-waterfall.ts demo-trace.json
```

Open the output in Perfetto. Each process shows one condition, with times relative to the start of its own draw. The trace contains the first measured sample per condition. The table gives medians of nine draws per condition after a warmup, rotating the three modes. Each draw includes initialization, rendering one 256 px tile and disposal with zero TTL and style reuse. The module is compiled before timing. The fixture generates a one-point MVT, a flat terrain image and one glyph. The loader delays the MVT by 10 ms, elevation by 65 ms and glyphs by 35 ms. Both glyph loaders receive the same glyph bytes.

| Inputs | Glyph loader | Wait for batch | Overlap | Overlap with warm glyphs |
| --- | --- | ---: | ---: | ---: |
| MVT | Range URL | 49.7 ms | 48.9 ms | 12.9 ms |
| MVT | Code points | 48.5 ms | 48.2 ms | 12.5 ms |
| MVT and DEM | Range URL | 106.1 ms | 73.6 ms | 73.1 ms |
| MVT and DEM | Code points | 110.6 ms | 73.9 ms | 73.5 ms |

All 108 measured draws matched the reference RGBA bytes for their terrain setting. With a DEM, median glyph start moved from 66.8 to 16.3 ms for ranges and from 67.8 to 16.2 ms for code points. Warm draws made no glyph calls. The warm mode uses an explicit cache for both compiled styles and decoded glyphs. No HTTP or encoded body cache is simulated. The timers isolate request ordering. Production latency depends on the host and network. The one-glyph fixture cannot show extra batches when several tiles contribute characters.

## Browser demo

Open the demo with `?trace=1` and record a browser performance trace while panning. The [worker](../../examples/browser/src/render-worker.ts) emits User Timing measures named `ml2drender.mvt`, `ml2drender.dem`, `ml2drender.glyph` and `ml2drender.resource`. Labels use style template prefixes and file extensions as hints. Times include loader cache hits. Byte counts describe response bodies returned to Wasm, not bytes transferred over the network. The custom measures omit URLs, glyph text and error details. Browser network tracks may still include URLs.

On the touch tile path, compare with `?trace=1&sharedGlyphs=1` only when the font responses are stable and reusable. Each worker owns one cache per style generation. The decoded glyph budget is 2 MiB, sprite sharing is disabled and the cache expires on first use after five seconds. This is additional to the existing encoded response cache. Desktop and continuous renderers already retain glyphs and skip this experiment. A decoded hit bypasses the HTTP loader entirely. Keep this option off for resources that cannot be reused.

## Other Wasm hosts

Use the same [timing adapter](../../examples/browser/src/resource-timing.ts) with a local event sink. The replay demonstrates both paths without a browser. Preserve the abort signal through to the actual request. Use separate cache scopes for different data permissions, font versions and loader policies. Reuse the same compiled Wasm module and cache across short-lived renderers within a scope, then dispose the cache when the scope ends.

```ts
// Once per scope, for hosts with stable font responses.
const shared = createCache({ glyphBytes: 2 << 20, spriteBytes: 0, maxAgeMs: 5000 });

// Once per request. The host supplies the loaders, classification and sink.
const timing = resourceTiming(record);
const renderer = await MapRenderer.init(style, {
  wasm, overlapGlyphs: true, cache: { ttlMs: 0, shared },
  loadResource: timing.resource(loadResource, classify),
  loadGlyphs: timing.glyphs(loadGlyphs),
});
try {
  return await renderer.renderTile(tile, { signal });
} finally {
  renderer.dispose();
}
```

Compare cold and warm requests separately. Track complete response latency including encoding, the fraction of draws that issue no glyph requests, glyph batches per draw, response bytes and peak memory under real concurrency. The [random city replay](short-lived-caches.md#requests) counts how many draws needed glyphs. A decoded hit can eliminate the wait entirely, while an early request can still finish before the last tile. Include a single tile, an independent slow DEM and a late tile that introduces more characters. A second glyph batch can offset the benefit of starting early. Keep the optimization configurable until those checks pass.
