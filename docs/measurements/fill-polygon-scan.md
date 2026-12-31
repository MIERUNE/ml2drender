---
type: Measurement
title: "Polygon scans for opaque fills"
status: stable
---

# Polygon scans for opaque fills

Compared with ml2drender 6f4ea91 on macOS arm64 (Apple M4 Pro) under a load average of about 5.

A solid opaque fill drew each earcut triangle on its own. On the Berlin fixture corner at z14.5 (768 × 768, `bright-v9.json` reduced to its background and `building` layers) a frame drew 7,955 triangles in 61,534 row runs for 200,792 pixels: 27 pixels per triangle. Per-triangle setup dominated.

The bucket now keeps the outline of each polygon's triangles: the directed edges left once triangles turned the same way cancel the edges they share. Drawing scans that outline row by row with the edge test the triangles use (`edge_cut`, same base point and products) and fills where more left edges than right ones lie to the left. A shared edge gives its two triangles exactly negated values, so leaving it out changes nothing.

A triangle also tests the lines of its edges beyond their ends. Through rounding this can matter for a pixel center next to a corner. A polygon with a corner within 1e-6 px of a center, but not on it, is drawn as triangles, as are polygons with a zero-area triangle, non-integer tile coordinates or screen coordinates of 2^20 px or more. Translucent fills, patterns and projected views keep the triangle path.

## Output

- `polygon_scan_matches_its_triangles` compares the scan with the union of the triangles' runs for 6,000 random polygons: self-intersecting rings, holes, collinear points, corners on pixel centers, rotated and mirrored transforms. A one-off run of 3,000,000 cases also matched (2.8 million scanned, 100,321 drawn as triangles).
- `pnpm test:render`: `results.json`, which holds a hash of each compared image, is byte-identical for its 1,851 entries. 1,113 pass and 30 fail before and after.
- WASM: the render-test styles drawn by both builds match in all 2,970 images (1,294 standard, 800 hillshade and 876 raster variants).
- Every frame of the sequences below has the same RGBA in both builds.

## Time

Mean milliseconds per frame on one reused renderer. The camera moves between the two zooms and back over 240 frames while panning 0.0008 degrees east, after 60 warm-up frames. Native columns list two runs of 360 frames (the first row: 480 frames after 240). WASM columns are CPU time (`process.cpuUsage`) over 300 frames on Node 26.13.0, drawing each frame with both builds in alternating order.

| Sequence | Native before | Native after | WASM before | WASM after |
| --- | ---: | ---: | ---: | ---: |
| Bright z14.5 ⇄ 16.5 | 4.78 / 5.00 | 4.16 / 4.36 | 5.02 | 4.37 |
| Bright z14.5 ⇄ 14.95 | 5.09 / 5.40 | 4.58 / 4.95 | 5.87 | 5.02 |
| Bright z16.05 ⇄ 16.5 | 3.33 / 3.59 | 2.78 / 2.76 | 3.89 | 3.28 |
| Bright, bearing 0 ⇄ 40° | 4.67 / 4.47 | 3.98 / 4.34 | 5.14 | 4.49 |
| Basic z14.5 ⇄ 16.5 | 1.50 / 1.50 | 1.08 / 1.06 | 2.19 | 1.54 |
| Bright `building` only, z14.5 ⇄ 14.95 | 2.19 / 2.19 | 1.71 / 1.62 | | |

## Follow-up on first render

The output and timing measurements above are for the initial implementation (0859c17). It sorted temporary records containing both endpoint coordinates, two indices and a winding sign. At z14 the cost of preparing buckets for four tiles could outweigh the savings from scanning visible polygons.

The revised implementation sorts one `u64` per triangle edge instead of 28 bytes. The key contains the two vertex indices in ascending order and a direction bit. Opposing edges with different indices but coincident endpoints produce opposite winding changes at the same scanline cut. The cached outline still uses two `u32` indices per edge.

With 6f4ea91 as the baseline, median paired changes in main-thread CPU time over 51 fresh renderers were:

| First render | Initial scan | Packed indices |
| --- | ---: | ---: |
| Bright z14 | +10.8% | +2.0% |
| Bright fill only z14 | +7.4% | −5.9% |

These are separate paired runs. The full-style change did not meet the benchmark's consistency criterion in either run. The initial run exceeded the 10% regression threshold.

Build each checkout with `pnpm build:wasm` and use the same fixture set (GL JS e99b5ba). From the candidate checkout, with the baseline in `../base`, run

```sh
pnpm bench base=../base head=. --paired --samples 51 --thread-cpu --filter '^bright (fill only )?z14$'
pnpm bench base=../base head=. --paired --samples 15
ML2D_VERIFY_REUSE=1 pnpm test:render
```

The full paired benchmark passed. Bright z14 took 3.9% longer on the first render by wall time. Reusing the z15 fill bucket reduced the fill-only time by 17.3%. Across 340 XYZ tiles at z14–17, time per tile fell by 5.5% for Bright and 11.7% for Basic (nine paired series each). Peak linear memory for those series went from 27.3 to 27.1 MiB for Bright and 11.0 to 11.9 MiB for Basic. Both builds peaked at 34.4 MiB across the full benchmark.

On the pinned fixture set the packed version and 6f4ea91 produced identical `results.json` files. Of 1,866 upstream tests, 1,122 passed, 30 had known differences and 714 were skipped. All 11 projected snapshots passed. Redrawing on the same renderer matched in all 1,163 runnable cases.

## Cost of the packed version (1975d81)

The WASM module grew from 3,558,720 to 3,575,093 bytes. On a clean rebuild with Rust 1.100 and SIMD enabled, `gzip -9cn` gave 1,286,392 → 1,292,425 bytes (+6,033 or 0.47%). With the same gzip command, the initial scan build was 1,293,917 bytes (+7,525).

Each cached outline edge uses two `u32` indices. To measure the effect on a renderer, compare 6f4ea91 and the packed version on the four dense Berlin tiles. The table shows WASM linear memory in 64 KiB pages. The last column compares the builds after each draw and reports the largest difference and the first frame where it occurred (frame 1 uses i = 0).

| View | Style | After 1 frame | After 360 frames | Largest gap |
| --- | --- | ---: | ---: | ---: |
| 768 × 768 | Bright | 194 → 199 | 279 → 287 | 8 pages at frame 91 |
| 768 × 768 | Basic | 150 → 156 | 198 → 206 | 8 pages at frame 31 |
| 768 × 768 | Bright buildings | 129 → 138 | 153 → 161 | 9 pages at frame 1 |
| 1660 × 1440 | Bright | 402 → 408 | 413 → 419 | 6 pages at frame 1 |
| 1660 × 1440 | Basic | 348 → 354 | 350 → 356 | 6 pages at frame 1 |
| 1660 × 1440 | Bright buildings | 312 → 318 | 312 → 318 | 6 pages at frame 1 |

Use a fresh renderer per build, style and viewport. Run the sequence below for frames 0–359 at zero bearing, starting at z14.5 for the smaller view and z15 for the larger one, both reaching z16.5. For buildings keep only the background and `building` layers of Bright. Serve local assets as in `scripts/bench.ts`. All four MVTs loaded in every case. Bright lacked two glyph ranges in the smaller view and three in the larger one in both builds. Basic and the building subset had no missing resources.

After each awaited `renderView`, read `renderer.backend.wasm.memory.buffer.byteLength / 65536` in Node 26.13.0. Linear memory grows in steps and never shrinks during a run. These values include allocator slack and temporary allocations and exclude JS memory.

The largest gap on the 768 × 768 Bright sweep dropped from 26 pages (1.625 MiB at frame 58) with 0859c17 to 8 pages (0.5 MiB) with packed indices. At frame 360 both versions used 8 more pages than 6f4ea91. The outline remains explicit even for simple rings so that omitted collinear vertices and other triangulation changes are respected.

## Scanning rows with two active edges

Compared with 1975d81, the scan skips the list of sorted intersections when only a left and a right edge are active. It stops before the next edge starts or either active edge expires. Each row still uses the same pixel-center tests. A new test covers entering and leaving a hole while both outer edges stay active.

On Node 26.13.0, the Bright fill-only z15 reuse case took 8.1% less main-thread CPU time (39 of 41 pairs faster). The z14 first-render difference was inconclusive for both Bright and its fill-only variant. Reproduce with 1975d81 built in `../pr` and the new build in `.`:

```sh
pnpm bench pr=../pr pair=. --paired --samples 41 --thread-cpu \
  --filter '^bright (fill only )?z14$|^bright fill only z15|^bright z15, 4 tiles|^basic z15'
```

A full run with `pnpm bench base=../base pr=../pr pair=. --paired --samples 15 --thread-cpu` compared 6f4ea91, 1975d81 and this version. Over 340 XYZ tiles, the median paired time fell by 2.0% for Bright and 3.3% for Basic relative to 1975d81, or 7.5% and 14.5% relative to 6f4ea91. All nine paired series improved for both styles. Bright z14 first render was 3.3% slower than 6f4ea91 in this run (inconclusive). Peak linear memory matched 1975d81 for both series, and all 31 benchmark image comparisons matched.

For the 768 × 768 sweeps below, alternate renderer order after each frame and measure each awaited `renderView` with `process.threadCpuUsage`. Means over 300 frames after 60 warm-ups in one run were:

| Style and zoom | 1975d81 (ms) | Paired edges (ms) | Linear memory after 360 frames, both builds |
| --- | ---: | ---: | ---: |
| Bright 14.5–16.5 | 4.30 | 4.14 | 287 pages |
| Basic 14.5–16.5 | 1.44 | 1.29 | 206 pages |
| Bright buildings 14.5–14.95 | 2.07 | 1.89 | 138 pages |

The WASM module grew by 923 bytes to 3,576,016 bytes. With `gzip -9cn` it grew by 334 bytes to 1,292,759 bytes (+6,367 vs 6f4ea91).

A separate experiment shared triangle fans for small, hole-free rings. It saved two to three pages on the Bright sweeps but showed no clear timing benefit in 41 pairs. The implementation here keeps earcut and the existing index storage.

## Reproduction

Use `fixtures/render/assets` with `styles/bright-v9.json` or `basic-v9.json`, replacing the `maplibre` source by `{"type":"vector","tiles":["local://tiles/{z}-{x}-{y}.mvt"],"maxzoom":14}`. Center the view on the north-west corner of tile 14/8803/5375 at 768 × 768, pixel ratio 1, no margin. For frame `i`, let `t = 1 - |2 (i mod 240) / 240 - 1|` and draw at zoom `z0 + (z1 - z0) t`, longitude plus `0.0008 t` and bearing `40 t` where stated. Native runs call `set_view`, serve `needs` from disk and call `render_frame` with a time advancing 16.67 ms per frame for a 180 ms fade. WASM runs call `renderView` on a `MapRenderer` with `cache: {ttlMs: Infinity}`.

## Build outlines on demand

Defer construction until an opaque, non-projected draw reaches a polygon after screen rejection. Cache the range in a shared array per bucket, including empty ranges when construction failed. Single triangles use their existing rasterizer. This keeps the packed edge keys and paired-edge scan from c8a7edd.

Build each revision in a separate target directory with SIMD enabled. Using the same JS host on macOS arm64 with Node 26.13.0, run

```sh
node scripts/bench.ts base=.:<6f4ea91.wasm> prior=.:<c8a7edd.wasm> lazy=.:<candidate.wasm> \
  --paired --thread-cpu --samples 51 \
  --filter '^bright (fill only |line only )?z14$|^bright fill only z15|^bright z15$'
```

Median paired time changes for the candidate. Counts show faster pairs.

| Case | vs 6f4ea91 | vs c8a7edd |
| --- | ---: | ---: |
| Bright z14 | −0.9% (34/51) | −2.0% (38/51) |
| Bright z15 | −7.0% (42/51) | +0.3% (23/51) |
| Bright fill only z14 | −8.3% (48/51) | +0.8% (23/51) |
| Bright fill only z15 reuse | −24.0% (51/51) | −0.2% (27/51) |
| Bright line only z14 | −0.7% (26/51) | −0.5% (26/51) |

The initial z14 regression did not recur. The incremental z14 change over c8a7edd fell short of the benchmark's consistency criterion. Repeated fills kept the speedup over 6f4ea91.

Use the Berlin sweep above at z14.5 to 16.5, no rotation, DPR 1, with `symbolFadeDuration: 180` and a 16.67 ms time step. Start a fresh instance per row and version. All 964 frames (0 through 240 inclusive per row) matched in RGBA and isFading across all three versions. Large views extend beyond the four local z14 tiles. Maximum linear memory in MiB includes allocator slack.

| View | 6f4ea91 | c8a7edd | On demand |
| --- | ---: | ---: | ---: |
| Bright 768 × 768 | 17.4375 | 17.9375 | 17.8125 |
| Basic 768 × 768 | 12.375 | 12.9375 | 12.75 |
| Bright 1660 × 1440 | 34.375 | 35.0625 | 35.125 |
| Basic 1660 × 1440 | 24.25 | 24.75 | 24.75 |

Growing the edge array can leave spare capacity. With 65,536 squares across four vector tiles, linear memory reached 34.1875 MiB versus 34.125 on c8a7edd and 32.8125 on 6f4ea91. Draw one opaque fill at [0, 0], z14, 768 × 768. Each extent-4096 tile has a 128 × 128 grid with a 24-unit square at the top left of each cell. The images matched. WASM size with `gzip -9nc` grew by 47 bytes over c8a7edd to 1,292,806 bytes.

## Solid fill outlines after d02249a

The Mercator solid-color outline loop visits adjacent screen vertices directly, adding the closing edge only for open rings. This avoids testing projection seams and interpolating unused pattern coordinates per segment. The line rasterizer can inline its acceptance test and blends directly without looking up the last source/destination pair. Patterned outlines and projected views still use the general segment traversal.

Compare d02249a to this change on macOS arm64 and Node 26.13.0. Build WASM with SIMD and run against the same fixtures and JS host.

```sh
node scripts/bench.ts base=.:<d02249a.wasm> next=.:<candidate.wasm> \
  --paired --thread-cpu --samples 41 \
  --filter '^bright (fill only |line only )?z14$|^bright fill only z15|^bright z15$'
```

| WASM case | Median paired change | Faster pairs |
| --- | ---: | ---: |
| Bright z14 | −0.8% | 24/41 |
| Bright z15 | −2.3% | 29/41 |
| Bright fill only z14 | −4.0% | 35/41 |
| Bright fill only z15 reuse | −10.2% | 38/41 |
| Bright line only z14 | +0.6% | 18/41 |

The isolated fill result does not carry over in full to a moving map. For the Berlin sweep above (z14.5 to 16.5 at 768 × 768, no rotation), native release runs used 60 warm-up frames followed by 240 measured frames on one renderer per run. Alternate build order across seven pairs. Median change in mean elapsed time per frame was −3.1% for Bright and −7.0% for Basic. Both improved in 7/7 pairs with matching full-frame hashes.

On WASM, alternate the order each frame. Use a 180 ms fade, compare all 241 frames and measure main-thread CPU time for the last 180. These are means in ms for a single sweep each, so small differences are inconclusive.

| Style | View | d02249a | Candidate |
| --- | --- | ---: | ---: |
| Bright | 768 × 768 | 4.053 | 4.018 |
| Basic | 768 × 768 | 1.204 | 1.196 |
| Bright | 1660 × 1440 | 15.135 | 15.051 |
| Basic | 1660 × 1440 | 4.457 | 4.480 |
| Bright | 768 × 768, bearing 0–40° | 4.173 | 4.091 |
| Basic | 768 × 768, bearing 0–40° | 1.319 | 1.297 |

All 1,446 WASM frames matched in RGBA and fade status. Peak linear memory was unchanged for each sweep. WASM gzip -9nc grew from 1,292,806 to 1,293,566 bytes (+760). The native fixture report was unchanged, including 30 existing GL JS differences. All 1,163 reuse checks matched.

The full paired thread-CPU benchmark passed with 31 matching image checks. The 340-tile series changed by −1.2% on Bright (9/9 faster) and −1.8% on Basic (8/9 faster, inconclusive by the benchmark criterion).

## Outlines without triangulation

A solid fill needs only the outline, but every polygon with a hole or a concave ring of more than 16 corners was still triangulated to find it. On basemap.at at z11.3, 27,874 polygons (487,478 points) took this path in one render, and triangulating and cancelling edges was about 30% of the CPU time.

`RingCheck` now takes the ring edges themselves, the outer ring in one direction and holes in the other, once it has shown that no two edges cross or overlap. Rings may share a corner without crossing there: 4,747 of those polygons, with half of the points, do. Up to 32 edges are compared in pairs, larger polygons in the cells of a grid. Anything else is triangulated as before.

First render at 800 × 600, compared with b61fb786. Instructions are retired by Node per render with `--no-liftoff`, from the difference of 10 and 2 renders with a new renderer each.

| View | b61fb786 | Without triangulation |
| --- | ---: | ---: |
| basemap.at z11.3 | 1,793 M | 1,533 M |
| swisstopo z11.3 | 787 M | 761 M |
| Americana z11.3 | 673 M | 653 M |
| GSI standard z15.6 | 455 M | 446 M |
| OpenFreeMap Liberty z15.6 | 363 M | 359 M |
| VersaTiles z6 (globe) | 1,122 M | 1,127 M |

The median CPU time of the first basemap.at render fell from 141 to 118 ms (11 renders each). Repeated renders take the same time. WASM gzip -9nc grew from 2,045,221 to 2,048,043 bytes (+2,822).

Of 198 views of public styles, 196 are identical. The other two are basemap.at at z11.3, where 48 and 203 pixels change. For the 14 polygons whose triangles have another area than their rings, earcut had covered part of a hole or covered an area twice, and the area inside the rings matches the new outline.
