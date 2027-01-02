---
type: Measurement
title: Memory budgets for compiled Wasm styles
status: stable
---

# Memory budgets for compiled Wasm styles

Keep `cache.reuseStyle` opt-in. Reusing a single Americana style roughly halved the time to initialize a renderer and draw a Tokyo tile. When styles with large inline GeoJSON indexes cycled through the cache, limiting their combined weight reduced memory but eliminated the speedup.

## What the budget covers

The [Wasm host](../../packages/ml2drender/src/index.ts) at `510948d` retains up to four compiled handles per instance. The candidate also limits their estimated size to 32 MiB. On a miss it evicts the least recently used handles before compiling. A style larger than the budget gets a temporary handle and leaves existing entries alone. Each active renderer keeps its own references even if the handle is evicted.

The estimate charges six bytes per UTF-16 code unit of serialized JSON (two for the key and four for compiled data), 2 KiB per original layer and the packed byte length of any local glyph table. This is a heuristic. Using [the counting allocator](../../scripts/source-heap.rs), the increase in outstanding allocation sizes across `style_compile` was about 2.6 bytes per code unit for Americana, 6.7 for Liberty, 7.4 for Bright and 8.1 for Basic. Measure after allocating the input, in a fresh instance per style. The layer allowance accounts for compact declarations. Source indexes, expression complexity and lazy allocations can all change the ratio.

The estimate bounds cache admission. It cannot cap transient compilation allocations, references held by active draws, JavaScript heap usage or the high-water mark of Wasm linear memory. No downloaded bytes, runtime images or loader results are shared by this change.

## Tokyo tile replay

Median milliseconds from the start of `MapRenderer.init` through the completion of `renderTile`, with a fresh renderer per request and `ttlMs: 0`. The last two columns compare the original four-entry cache with the candidate. They show maximum Wasm linear memory and maximum outstanding Rust allocation sizes after disposal, in MiB. All variants produced identical RGBA for each input.

| Request sequence | Reuse off | Four entries | Four and 32 MiB | Wasm MiB | Live Rust MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Liberty | 13.22 | 11.47 | 11.42 | 8.12 → 8.12 | 0.35 → 0.35 |
| Americana | 44.27 | 21.28 | 21.37 | 20.81 → 20.81 | 3.25 → 3.25 |
| Two Americana variants, alternating | 43.63 | 20.95 | 20.94 | 24.31 → 24.31 | 6.49 → 6.49 |
| Four Americana variants, rotating | 43.32 | 21.05 | 21.14 | 31.44 → 31.44 | 12.98 → 12.98 |
| Four Americana variants, twice each | 43.88 | 21.17 | 21.16 | 31.44 → 31.44 | 12.98 → 12.98 |
| Four inline point indexes, rotating | 21.19 | 3.87 | 21.14 | 47.31 → 38.38 | 20.00 → 10.00 |

An earlier 16 MiB trial fit only two Americana variants. Cycling through four increased the median from 21.75 to 46.21 ms while reducing Wasm memory from 31.44 to 26.44 MiB. The 32 MiB budget preserves reuse for this set but still fits only two of the four synthetic indexes. Neither threshold is universally optimal.

## Reproduction and limits

Run the [replay](style-cache.ts) with Node 24.22.1 from the candidate checkout. Both hosts use the same Wasm binary. The baseline checkout is `510948d`. Each sequence and variant gets its own module, one warmup cycle and 24 measured draws. Execution order rotates. The [samples](style-cache.json) group both trials by budget in MiB, sequence and variant. Within each series, array indexes correspond to draw order. The replay checks all hashes and emits per-draw milliseconds, 64 KiB pages and, when available, live bytes. The normal build provides times and pages. A separate build with the [benchmark allocator](../../scripts/bench-source-edits.md) provides live bytes only.

```sh
node docs/measurements/style-cache.ts /path/to/baseline /path/to/snapshot /path/to/14-14552-6452.mvt > /tmp/style-time.json
node docs/measurements/style-cache.ts /path/to/baseline /path/to/snapshot /path/to/14-14552-6452.mvt /path/to/count.wasm > /tmp/style-live.json
```

The local snapshot contains `styles/liberty.json`, `styles/americana.json` and `cache/` with URL slashes replaced by `%2F`. These inputs are not bundled. The loader reads local files only. It used Noto Sans Regular 0–255 for 25 missing glyph URLs in both hosts. The 512 px tile uses DPR 1 and no margin. Sequences use 0 for Liberty, 1–4 for Americana with distinct background paints and 5–8 for synthetic styles with 20,000 inline points each outside the view. The synthetic case isolates index costs. The replay excludes network delays, overlapping requests and production Workers memory pressure.

## Original 1× shared-cache replay

The [shared-cache replay](style-cache.ts) uses the same local snapshot, tile and 25 glyph stand-ins. It creates a fresh renderer and loader closure per draw and compares no cache, an explicit style cache with zero glyph bytes, and an explicit cache with both default budgets. Each variant uses a distinct Wasm instance and renders the same tile three times before 15 measured draws, rotating the order. All 90 measured images matched the RGBA hash for their style.

| Style | No cache ms | Styles ms | Styles and glyphs ms | Glyph loader calls per warm draw | Wasm pages |
| --- | ---: | ---: | ---: | ---: | ---: |
| Liberty | 12.74 | 10.96 | 9.81 | 105 → 105 → 0 | 130 → 130 → 131 |
| Americana | 44.67 | 21.23 | 20.73 | 139 → 139 → 0 | 333 → 333 → 333 |

Times are medians. Counts and maximum pages follow the same column order. A warm hit avoids a call to the loader. The local replay has no network delay and cannot predict transfer savings, hit rates when moving to new tiles or total isolate memory. The [samples](shared-cache.json) use sequence 0 for Liberty and 1 for Americana. Run from the checkout containing the shared-cache implementation with its own Wasm build.

```sh
node docs/measurements/style-cache.ts . /path/to/snapshot /path/to/14-14552-6452.mvt --shared --1x-only
```

## Shared cache at 1× and 2×

The [density replay](style-cache.ts) holds tile 14/14552/6452 and the 512 CSS pixel tile size fixed. Pixel ratios 1 and 2 produce 512 × 512 and 1024 × 1024 RGBA images. Each style and schedule runs in a fresh Wasm instance per cache setting. Each draw creates a new renderer and loader closure with zero TTL. Each density gets three warmups and 15 measured renders per schedule. The first variant rotates between draws.

These samples use the renderer at `7d8c539` with **no glyph substitutions**. The snapshot now includes the 25 missing Americana glyph responses and matching normal and high-density sprite pairs. Compare variants within this run because the earlier fixture set was different.

| Style | Fixed ratio | No sharing ms | Styles ms | Styles and glyphs ms | Max Wasm pages in the same order |
| --- | ---: | ---: | ---: | ---: | --- |
| Liberty | 1× | 12.67 | 11.01 | 9.78 | 130 / 130 / 131 |
| Liberty | 2× | 20.16 | 18.44 | 17.33 | 203 / 203 / 268 |
| Americana | 1× | 43.61 | 20.90 | 20.21 | 333 / 333 / 333 |
| Americana | 2× | 50.98 | 28.16 | 27.80 | 436 / 333 / 333 |

The next table uses a single shared cache for both densities and alternates them, starting at the indicated ratio. Times are medians from initialization through rendering. Linear memory is the maximum for the whole schedule. Live Rust allocations are sampled after renderer disposal in a second build with the counting allocator.

| Style | First ratio | 1× ms | 2× ms | Max linear MiB | Live Rust MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Liberty | 1× | 9.65 | 17.48 | 13.56 | 0.66 |
| Liberty | 2× | 9.53 | 17.13 | 16.75 | 0.66 |
| Americana | 1× | 20.68 | 27.90 | 20.81 | 3.35 |
| Americana | 2× | 20.61 | 28.88 | 20.81 | 3.35 |

Liberty at fixed 2× grew by 65 Wasm pages (4.06 MiB) when adding glyphs to style reuse. Outstanding Rust allocations grew by only 0.31 MiB. Order changed the linear memory high-water mark even though both orders retained the same amount. This warrants checking both orders on memory-constrained hosts. The experiment does not identify which allocation caused growth or measure total isolate memory.

At both densities and in both orders, warm glyph calls went from 105 to zero for Liberty and from 139 to zero for Americana. Each render still loaded one matching sprite JSON and PNG pair. These are local loader calls. All 540 measured outputs per build matched the same-style, same-density reference across settings, orders and both builds.

The [samples](shared-cache-dpr.json) use sequence 0 for Liberty and 1 for Americana. Schedules 1 and 2 are fixed. Schedules 12 and 21 alternate in the indicated order. Each series stores its 15 observations in draw order, with constant values stored once. Times, linear memory pages and cache size estimates come from the regular build. Live bytes come from the instrumented build. Sheet hashes cover the regular JSON and PNG followed by the 2× JSON and PNG.

Use the snapshot layout above with all glyph responses and both sprite densities present. A missing input fails the density replay. The earlier 1× experiment retains its original fallback with `--1x-only`.

```sh
node docs/measurements/style-cache.ts . /path/to/snapshot /path/to/14-14552-6452.mvt --shared
node docs/measurements/style-cache.ts . /path/to/snapshot /path/to/14-14552-6452.mvt /path/to/count.wasm --shared
```

## Mixing three styles and both pixel ratios

The [mixed replay](mixed-style-cache.ts) tested the renderer at `a42697c` with MIERUNE Streets, Gray and Dark on the same 36 Tokyo tiles at z14 (x 14549–14554, y 6449–6454). All six combinations of style and pixel ratio appear once per tile in a shuffled stream of 216 draws. These styles share their glyph and sprite URLs. The snapshot lacked elevation tiles, so this run omitted the hillshade source and its layer in each style. All 191 requested files were available locally.

Each variant starts empty with its own Wasm instance. Each draw creates a renderer and loader with `ttlMs: 0`, renders a 512 CSS pixel tile with zero margin and disposes the renderer. The instance and any shared cache survive style and density changes. The first variant rotates after each job. Times include initialization through disposal and exclude loading files from disk, hashing and network I/O. The table shows medians across 108 draws per density, including cache misses, on macOS arm64 with Node 24.22.1.

| Shared | 1× ms | 2× ms | Mean glyph range calls per draw | Max linear MiB | Live Rust MiB after last disposal |
| --- | ---: | ---: | ---: | ---: | ---: |
| Nothing | 12.16 | 16.90 | 91.94 | 18.81 | 0.003 |
| Styles | 9.72 | 14.61 | 91.94 | 20.63 | 1.97 |
| Glyphs | 11.23 | 16.26 | 3.74 | 20.69 | 1.78 |
| Both | 8.53 | 13.46 | 3.74 | 23.69 | 3.75 |

| Style | 1× off ms | 1× both ms | 2× off ms | 2× both ms |
| --- | ---: | ---: | ---: | ---: |
| Streets | 12.16 | 8.54 | 17.20 | 13.54 |
| Gray | 11.99 | 8.57 | 16.20 | 12.97 |
| Dark | 12.34 | 8.53 | 17.24 | 13.81 |

A second process replayed the same order. Sharing both reduced the medians from 12.36 to 8.73 ms at 1× and from 17.48 to 13.79 ms at 2×. In both runs 182 of 216 draws made no glyph request with shared glyphs. Every draw still requested a sprite index and PNG matching its density.

Starting four draws together on one instance reduced the median time for a batch of four from 58.89 to 44.76 ms with both caches. The linear memory high-water mark rose from 35.25 to 38.94 MiB. Glyph calls averaged 4.48 per draw with sharing. These promises overlap on one thread. Linear memory excludes JavaScript buffers and other isolate costs.

All four variants matched the unshared RGBA reference for all 216 jobs in both processes, the overlapping replay and the counting build. The [samples](mixed-style-cache.json) store jobs as style index (Streets, Gray, Dark), x, y and pixel ratio. Arrays follow job order, with one entry per four consecutive jobs for batch metrics. Live bytes come from the counting allocator. Cache size estimates and linear memory pages come from the regular build.

Reproduce with `data/{streets,gray,dark}.json` and a `cache/` directory containing each decoded HTTP response under the lowercase SHA-1 hex digest of its URL. The script only reads local files. Omit `--no-dem` to include hillshade when elevation responses are available.

```sh
node docs/measurements/mixed-style-cache.ts /path/to/snapshot --no-dem
node docs/measurements/mixed-style-cache.ts /path/to/snapshot --no-dem --overlap
node docs/measurements/mixed-style-cache.ts /path/to/snapshot /path/to/count.wasm --no-dem
```
