---
type: Measurement
title: Overlapping glyph requests with slow tiles
status: draft
---

# Overlapping glyph requests with slow tiles

The browser demo enables `overlapGlyphs` for blocking Wasm draws. A short-lived host can opt in with the same option and use its own `loadGlyphs` callback. The best case is a label-bearing tile that arrives well before an independent resource. If the last tile adds text, fetching early can cost another batch.

## Offline replay

Run `node scripts/bench-waterfall.ts trace.json 5` from the repository root with the render fixtures and Wasm built. The script prints medians and maximum Wasm page counts as JSON lines. It records the first pair of each condition in Trace Event format. In the trace, each draw starts at its own time zero. Read the independent request lanes alongside the synchronous Wasm calls. Loader times include scheduling delays. No resource URLs or label text are recorded.

The experiment used Node 24.22.1 and the same Wasm binary as the Tokyo replay. The early response budget was 4 MiB with a positive TTL, enough for all four Berlin ranges. Each condition alternated five pairs with the option off and on. Time covers the render call including resource waits, excluding initialization and encoding. Both modes used the same Bright Berlin vector and font fixtures, one sprite sheet at both pixel ratios and 512 CSS pixels per side. The range loader used a fresh renderer with infinite TTL. The code-point loader used zero TTL and returned the relevant fixture ranges together per font, with one delay per batch. The simulation has no bandwidth limit or network cache.

## Slower elevation tile

A single z14 output tile at 8802/5374 combines the vector tile with an independent hillshade layer. Its elevation bytes come from a terrain fixture at another location. The DEM takes 150 ms and each other resource takes 50 ms. In the first range-loader pair at 1x, glyph downloads started at 154 ms with the option off and 56 ms with it on. All four ranges finished before the DEM in the latter draw.

| Loader | Pixel ratio | Off (ms) | On (ms) | Glyph calls per draw |
| --- | --- | ---: | ---: | ---: |
| Range URLs | 1x | 214.5 | 165.5 | 4 |
| Range URLs | 2x | 231.4 | 178.5 | 4 |
| Code points | 1x | 220.5 | 167.8 | 1 |
| Code points | 2x | 227.2 | 178.1 | 1 |

## Slower vector tile

A view at z15.25 covers four vector tiles without a DEM. Each resource takes 50 ms except the named tile, which takes 150 ms.

| Late tile | Range URLs 1x, off → on (ms) | Code points 1x, off → on (ms) | Code-point batches, off → on |
| --- | ---: | ---: | ---: |
| None | 111.1 → 113.4 | 111.6 → 111.4 | 1 → 1 |
| 8802/5374 | 209.0 → 208.8 | 211.5 → 214.0 | 1 → 2 |
| 8802/5375 | 211.3 → 211.3 | 210.0 → 213.9 | 1 → 2 |
| 8803/5374 | 212.1 → 160.6 | 215.5 → 218.6 | 1 → 2 |
| 8803/5375 | 213.7 → 161.2 | 211.1 → 159.4 | 1 → 1 |

The same tiles saved roughly one round trip at 2x. For 8803/5374 the late characters belong to ranges already delivered. The range loader can supply the bytes again locally. The custom loader receives a second request for the missing characters. Keep the option off when batching all characters in one request matters more than overlapping I/O.

All 280 measured renders matched the corresponding reference RGBA bytes, including the zero-delay controls. Maximum Wasm pages did not increase in any pair of conditions. This excludes JavaScript memory. Early range responses are retained per draw up to 32 MiB, or 1 MiB with zero TTL. Check request counts, traffic, peak memory and latency on the target host before enabling this for large character sets. These numbers measure synthetic delays and do not predict browser frame rates or production latency.

## Tokyo with nine tiles

The [Tokyo replay](tokyo-glyphs.ts) tests what happens when a later tile needs additional characters from a range that has already arrived. The host can feed the same PBF back into Wasm if it still has the bytes. With a positive TTL, 32 MiB covered all requested ranges for both styles. The previous 4 MiB budget left Liberty requesting about 7 MB more per draw at the median. Americana saw little change between budgets.

| Style | TTL | Overlap budget | Draw (ms) | Paired change vs off (ms) | Glyph calls | Glyph MB | Total needs (ms) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| Liberty | 5 min | Off | 488.7 | — | 151 | 28.47 | 3.0 |
| Liberty | 5 min | 4 MiB | 431.5 | −49.6 | 187.5 | 35.49 | 9.3 |
| Liberty | 5 min | 32 MiB | 384.9 | −98.9 | 151 | 28.47 | 9.2 |
| Americana | 5 min | Off | 465.1 | — | 231 | 6.48 | 5.1 |
| Americana | 5 min | 4 MiB | 398.7 | −61.3 | 231 | 6.48 | 17.5 |
| Americana | 5 min | 32 MiB | 399.9 | −61.4 | 231 | 6.48 | 17.4 |
| Liberty | 0 | Off | 489.0 | — | 151 | 28.47 | 3.5 |
| Liberty | 0 | 1 MiB | 439.3 | −47.6 | 201 | 38.12 | 9.4 |
| Americana | 0 | Off | 463.7 | — | 231 | 6.48 | 5.3 |
| Americana | 0 | 1 MiB | 402.8 | −60.8 | 237 | 6.98 | 17.7 |

The [140 measured draws](tokyo-glyphs.json) matched the reference RGBA hash for each style. Values are medians of 14 seeds after two warmups. Paired changes use per-seed differences at the same TTL. At 32 MiB all 14 seeds improved for each style. Zero TTL retains at most 1 MiB to limit memory per concurrent draw. It still repeated some loader calls and improved 9 of 14 seeds for Liberty. These figures count bytes returned by the loader, including repeated responses. Actual network traffic depends on HTTP caching. The replay keeps fixtures in memory and cannot measure peak host memory.

The camera covers 1536 × 1536 CSS pixels at pixel ratio 1, centered on 14/14552/6452. Each tile and glyph request has a simulated lognormal delay with median 50 ms and log standard deviation 0.6 keyed by seed, URL and attempt. TileJSON and sprites have no added delay. There is no connection or bandwidth limit. The 76 missing glyph responses across both styles use the same Noto Sans Regular 0–255 stand-in, which affects byte counts and text coverage.

Run from the checkout root with a built Wasm package. Supply a local snapshot containing `styles/liberty.json`, `styles/americana.json` and `cache/` keyed by URL with slashes replaced by `%2F`. The tile directory contains `14-{x}-{y}.mvt` for x 14551–14553 and y 6451–6453. No resources are downloaded. Variant 0 disables overlap, and variant 1 uses the current budgets. An optional fourth argument pointing to a checkout with the positive TTL budget set to 4 MiB adds variant 2. All variants use the same Wasm module.

```sh
node docs/measurements/tokyo-glyphs.ts /path/to/snapshot /path/to/tiles /tmp/tokyo-results.json
```
