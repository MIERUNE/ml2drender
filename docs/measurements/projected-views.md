---
type: Measurement
title: "Projected views during pans and overlapping requests"
status: stable
---

# Projected views during pans and overlapping requests

The ordinary Web Mercator camera can place MVT geometry in pixels with a scale, rotation and translation. A PROJJSON camera also builds an inverse mesh for coverage, derives curved tile masks and tests how much projected edges bend. Fills can require triangulation and subdivision before the renderer knows which polygons are on screen. The ordinary camera can postpone triangulation. Rendering EPSG:3857 through both paths helps separate that extra work from the choice of projection. The paths have different clipping and approximation rules.

## Berlin replay

We compared `3774ebd` with the reuse changes on macOS arm64, Rust 1.100.1 and Node 24.22.1. Bright v9 at z15 pans slightly across the intersection of four z14 Berlin vector tiles. The loader uses local fixtures, substitutes two missing fonts as in `scripts/bench.ts` and yields once per resource. This measures CPU work without network latency. A common zoom fixes the nominal scale at the equator. Ground coverage and visible features can differ across projections.

The table shows median milliseconds over 31 pairs after six warmup pairs, with order alternating. Percentages are medians of paired ratios. The last column gives a second process's paired result. LRU retains tiles and buckets. The four-view case drops tiles between batches and interleaves four requests on one renderer. Each run compared RGBA byte for byte between revisions for all 703 output pairs, including warmups. All matched.

| Camera | Size | Cache | Before (ms) | After (ms) | Change | Repeat |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Ordinary Web Mercator | 512 | LRU | 1.81 | 1.83 | +0.1% | −0.5% |
| Ordinary Web Mercator | 1024 | LRU | 5.08 | 5.01 | +0.4% | −1.3% |
| Projected EPSG:3857 | 512 | LRU | 3.34 | 2.55 | −24.6% | −25.2% |
| Projected EPSG:3857 | 1024 | LRU | 13.16 | 12.86 | −4.0% | −2.7% |
| LAEA Europe | 512 | LRU | 3.78 | 3.42 | −8.6% | −9.6% |
| LAEA Europe | 1024 | LRU | 12.69 | 12.29 | −2.9% | −4.4% |
| LCC Europe | 512 | LRU | 4.10 | 3.73 | −10.3% | −7.9% |
| LCC Europe | 1024 | LRU | 13.41 | 13.04 | −2.8% | −2.6% |
| Equal Earth | 512 | LRU | 5.50 | 3.95 | −20.4% | −21.0% |
| Equal Earth | 1024 | LRU | 16.45 | 15.86 | −3.4% | −3.1% |
| LAEA Europe | 1024 | None | 21.48 | 20.95 | −2.0% | −1.2% |
| LAEA Europe, four views | 1024 | None | 76.09 | 72.07 | −5.2% | −5.7% |

In a separate timing probe on the baseline, setting up one changed 1024 px LAEA camera took about 0.55 ms. Most of the difference persists during drawing. Layer subsets share work, so their individual timings cannot be added. The next useful comparison is projected fill and line drawing with the same tile retention, clipping and antialiasing settings.

## What is reused

- The Wasm host holds one parsed projection per instance. A camera also remembers its grid's zoom-zero scale. In the second run, 1,000 LAEA calls to `project` took 21.278 → 0.129 ms and `unproject` took 21.335 → 0.209 ms. The frame timings above already include the camera call. Bulk coordinate throughput does not predict frame speed.
- In the original reuse benchmarks, cameras with identical PROJJSON shared the projection, latitude cache and up to eight 25 × 25 tile grids (about 78 KiB). The renderer still tests flatness and fits the screen-space transform for the current view. Adjacent interior cells with one owner emit a single span per row. Boundary cells retain individual tests.
- The inverse mesh moves into shared storage without copying the nodes. While requests overlap, the renderer may retain three displaced views with less than 1 MiB total of nodes and PROJJSON. It excludes empty views, incomplete coverage and large edge caches. The last request releases inactive views.
- Wasm linear memory in the four-view case went from 16.625 to 14 MiB. The largest increase across the single-view cases was 0.1875 MiB. These are allocated Wasm pages, excluding JS and host memory. The module grew by 3,561 bytes with `gzip -9n`.
- A separate trial deferred triangulation when a flat polygon's bounding diagonal guaranteed that no edge needed subdivision. Gains were small and allocated memory grew from 17.1875 to 21 MiB on 1024 px LAEA and Equal Earth with LRU. This trial is excluded.

## Reproduction

Use two checkouts with the same Rust and Node versions and the render fixtures available in the candidate checkout. Build each from its own workspace root with the same Wasm flags.

```sh
cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm
gzip -9nc target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm | wc -c
```

From the candidate checkout run the following twice, pointing to the baseline checkout.

```sh
node scripts/bench-projected.ts ../baseline 31
node scripts/bench.ts base=../baseline head=. --filter 'LAEA|Conus Albers' --samples 5 --paired
```

The second command checks the existing fixed-camera workloads, including a raster case. All three images matched in the five-pair check. The Conus Albers timing was inconclusive.

## Berlin follow-up with a larger grid cache

At `3a71e32`, a stationary 1024 px EPSG:3857 view of the same intersection requested 16 projected grids every frame. The order repeated. An instrumented build counted 16 rebuilds per warm frame at both 8 and 12 entries, and zero at 16 and 24. This also happened with tile LRU enabled. In this case the 16-entry limit adds up to 78.125 KiB of grid coordinates per active CRS, allocated on demand. Larger footprints can still exceed the limit.

With tile LRU enabled, the instrumented total for projected EPSG:3857 fills dropped from 6.43 to 3.63 ms, including a change from 2.75 to 0.03 ms in the grid check. Ordinary Mercator fills took 2.35 ms in the same run. Without tile retention the grid check runs during bucket construction. Its cost is included in the bucket time. Timings from instrumented and uninstrumented builds should be compared separately.

The table compares the original limit of eight with sixteen in two runs of the Berlin replay above, with 21 measured pairs after six warm-up pairs per case. Times are full-view medians in milliseconds for the first run. Percentages are medians of paired changes. All RGBA buffers matched including warm-ups. The ordinary Web Mercator camera is a control.

| Camera | px | Tile cache | Views | Eight | Sixteen | Paired | Repeat |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| web | 1024 | lru | 1 | 5.20 | 5.24 | 1.8% | 0.5% |
| web | 1024 | none | 1 | 9.20 | 9.54 | 1.4% | -0.4% |
| 3857 | 512 | lru | 1 | 2.64 | 2.66 | -0.3% | -1.1% |
| 3857 | 1024 | lru | 1 | 13.08 | 10.56 | -20.6% | -22.3% |
| 3857 | 1024 | none | 1 | 20.21 | 17.58 | -12.8% | -13.2% |
| 3035 | 512 | lru | 1 | 3.51 | 3.58 | 4.6% | -0.4% |
| 3035 | 1024 | lru | 1 | 12.62 | 11.67 | -7.2% | -6.0% |
| 3035 | 1024 | none | 1 | 20.98 | 20.52 | -3.7% | -4.1% |
| 3034 | 1024 | lru | 1 | 12.85 | 12.23 | -4.3% | 9.1% |
| 3034 | 1024 | none | 1 | 21.77 | 21.07 | -3.2% | -3.2% |
| 8857 | 1024 | lru | 1 | 15.22 | 11.92 | -21.4% | -20.4% |
| 8857 | 1024 | none | 1 | 23.79 | 20.84 | -12.9% | -13.9% |
| 3035 | 1024 | none | 4 | 70.40 | 67.22 | -4.8% | -5.1% |

EPSG:3034 with LRU showed a 9.1% slowdown in the second run. Three isolated repeats of the 1024 px case with 41 measured pairs each gave −5.1%, −4.8% and −4.5%. The slowdown did not recur and its cause is unknown. Across the two full runs the largest increase in allocated Wasm pages was 0.0625 MiB. The 512 px cases showed no consistent benefit.

## Tile cubics in place of the projection

Bucket construction used to evaluate the projection for every vertex of a new tile. Where a tile is smooth, a bicubic fitted to 16 nodes of its 25 × 25 grid now stands in for it. All 625 nodes check the fit, and a tile keeps the exact formulas if any is off by 0.0001 CSS px or more. Points past the tile's buffer, globes and z0 tiles are always exact.

The table shows median milliseconds over 12 renders after four warmups on macOS arm64 with Node 24.22.1. Bright v9 draws the four z14 Berlin tiles in a 1.6 km box at 512 px without retaining tiles. Ordinary fixtures and local loading apply as in the replay above. The two builds ran in turn, with the ranges covering the undisturbed runs.

| Projection | Exact | Cubic |
| --- | ---: | ---: |
| Azimuthal Equidistant, ellipsoid | 82–83 | 15 |
| Gnomonic, ellipsoid | 83–84 | 15–16 |
| Mollweide | 28 | 13–14 |
| Transverse Mercator (UTM 33N) | 25 | 13 |
| Oblique Stereographic | 25 | 13–14 |
| Cassini-Soldner | 23 | 13 |
| Lambert Conformal Conic | 22 | 13 |
| Winkel Tripel | 21 | 13 |
| Equal Earth | 20 | 13 |
| Polar Stereographic | 18 | 13 |
| Lambert Azimuthal Equal Area | 17–18 | 13–14 |

With tiles retained the frames took about 4 ms before and after, or 6 ms for the two geodesic projections. World views gain little because most of their tiles curve too much for the bicubic. RGBA matched in all 128 comparisons, which covered 16 projections at eight cameras from z2 to z18.4. Peak Wasm memory over that set went from 21.3125 to 21.875 MiB and the gzipped module grew by 3,736 bytes.

The inverse of Azimuthal Equidistant no longer measures the geodesic back. No point of an oblate ellipsoid has its cut locus nearer than π·b, where the domain ends. A world raster at 512 px went from about 9 to 4.8 ms.

## World views with thin lines from their center lines

Projected tiles used to draw most lines as strips of triangles, stored with two or more 40-byte vertices for each point. Thin solid lines now go through the painter that ordinary Web Mercator uses, which shades pixels by their distance from the center line. A bucket then keeps only its points and their CRS coordinates, 32 bytes each. Dashed, cased, offset, patterned and very wide lines still use strips.

The table compares `22c7f14` with this change on macOS arm64 with Node.js. The MapLibre demo tiles style is drawn at 1400 × 800 with tiles retained. "Pan" moves the view by 0.7° a frame, "center" moves the projection's central longitude with the view by 0.35°. Times are median milliseconds of the first of two alternating runs, which agreed within 3%. The machine was busy: the same views took about a third less time earlier that day, with similar ratios.

| View | Still | Pan | Center | Wasm memory |
| --- | ---: | ---: | ---: | ---: |
| Orthographic, zoom 2.29 | 265 → 110 | 312 → 157 | 505 → 325 | 80 → 32 MiB |
| Azimuthal Equidistant world, zoom 0.67 | 452 → 273 | 551 → 378 | 1026 → 943 | 37 → 17 MiB |
| Robinson world, zoom 1.3 | 175 → 78 | 214 → 117 | 297 → 178 | 54 → 19 MiB |
| Ordinary Web Mercator, zoom 2.29 | 26 → 27 | 26 → 26 | | 13 → 13 MiB |

Web Mercator output is identical. In the projected views 4 to 6% of the pixels change, and 1 to 3% by more than 16 of 255. Most are at tight bends, such as small islands, where overlapping triangles blended a line over itself. The new pixels are closer to a render at four times the resolution.

## Series for the azimuthal equidistant projection and shifted fills

Drawing projects long rows of vertices, and may use approximations that do not move pixels. Azimuthal Equidistant rows now use Vincenty's series with the origin's part computed once, instead of solving a geodesic for each point. The result stays within a few millimetres of GeographicLib, which still handles points near the antipode and the public coordinate calls. Orthographic rows take the sine and cosine of the latitude directly from the Mercator y.

Fills with `fill-translate`, such as the building tops of the Bright style, were always projected point by point. They now use the tile's quadratic, shifted by the translation. It is still used only where it matches the projection within 0.005 device pixels. Allowing 0.05 pixels made no clear difference to these times.

The tables compare `8afdff4` with this change on macOS arm64 with Node.js, in median milliseconds. The world views repeat the replay of the previous section.

| View | Still | Pan | Center |
| --- | ---: | ---: | ---: |
| Orthographic, zoom 2.29 | 110 → 92 | 157 → 134 | 326 → 231 |
| Azimuthal Equidistant world, zoom 0.67 | 273 → 66 | 380 → 156 | 953 → 224 |

The city pan draws the Bright style over the Berlin fixture tiles at 1024 × 1024 and alternates between two positions 0.00013° apart. Each cell has the medians of two runs of 40 frames, on a busy machine.

| CRS | Zoom 15 | Zoom 15.717 |
| --- | ---: | ---: |
| EPSG:3857 | 16.8, 16.0 → 16.2, 15.4 | 12.7, 14.6 → 9.0, 10.1 |
| LAEA Europe (EPSG:3035) | 18.3, 19.5 → 17.7, 18.6 | 22.4, 23.8 → 17.7, 16.9 |
| Equal Earth (EPSG:8857) | 19.3, 19.0 → 17.5, 18.5 | 21.7, 22.0 → 14.9, 16.0 |

The first frame of each world replay is identical. In the city views at most 32 of 1,048,576 pixels change, by up to 19 of 255. Ordinary Web Mercator output is identical.

## Replay of a moving projection center

Build each revision as in the Berlin replay. Save the two Wasm files as `before.wasm` and `after.wasm`. Populate a local `tiles` directory with the 21 MapLibre demo tiles at z0 through z2 from `https://demotiles.maplibre.org/tiles/{z}/{x}/{y}.pbf`, named `{z}-{x}-{y}.pbf`. Run each comparison twice from the candidate root. Output includes changed pixels, the largest channel difference, pixels differing by more than 16 and both memory capacities.

```sh
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles drag
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles pan
cargo test --locked -p ml2d-projection --lib
cargo test --locked -p ml2d-projection --lib compare_world_and_perspective_grids_with_proj -- --ignored
```

## Skipping curvature probes on a sphere

The baseline is `d0ca631`, including the orthographic latitude cache. The renderer can keep a short edge between the same two tile coordinates when an upper bound on its deviation is below the usual tolerance and the full edge stays on one side of the horizon. The bound applies only to the exact spherical orthographic projection. The regular bend test still handles uncertain crossings, long segments, ellipsoids and fitted tile polynomials.

To reproduce, use the moving-center replay above with `Orthographic` after the motion argument. Run each motion twice with separate Node processes. The table gives the first run's median milliseconds and the median of paired changes in each run.

| Motion | Before (ms) | After (ms) | Change | Repeat | Wasm memory (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Drag | 285.9 | 229.8 | −19.4% | −19.6% | 31.69 → 31.69 |
| Pan | 155.2 | 154.3 | −0.3% | +0.1% | 34.31 → 34.31 |

In separate instrumented builds, count each call to the projection callback inside `densify_into`, resetting the counter after every frame. The median of the nine measured frames went from 1,313,564 to 213,284 calls for drag (−83.8%). Pan stayed at 185,864. These counts include interpolated evaluations. The renderer keeps all input vertices and still runs the ordinary horizon search when the clearance test is inconclusive.

Both orthographic runs and one control run of Azimuthal Equidistant (use `54032` instead of `Orthographic`) matched RGBA byte for byte on all 66 pairs, including warmups. The control changed by +0.1% for drag and −0.4% for pan. The gzipped Wasm module measured 1,785,932 bytes before and 1,785,806 bytes after.

For a wider range of horizon crossings, the same drag replay also matched all 11 pairs with bearings increasing by 17° from zero and centers at (0, 0), (180, 0), (−179.999, −20), (179.999, 20), (0, 84), (0, −84), (90, 45), (−90, −45), (135, 0), (0.0001, 0.0001) and (−120, 33). A separate drag run against `983a017` from the thin-line change measured the combined effect of latitude caching and short chords at 345.3 → 230.5 ms (−33.4%), with identical pixels in all 11 pairs.

The Berlin replay above at 1024 px with one view, 21 pairs after six warmups, both tile policies and all five cameras matched on all 540 pairs across two processes. The paired changes ranged from −0.8% to +0.9%.

## Solid backgrounds and the orthographic horizon

We profiled `a5c209b` with the moving-center replay above. The world view spends about 47 ms per frame on the background and domain edge even when the projection origin stays fixed. Geometry reuse alone would leave that cost in place.

### Where the time went

For this diagnostic run, bracket the Rust scopes below with an imported host clock using `performance.now()`. Charge the interval between callbacks only to the innermost active scope. Sum the named scopes within each frame before taking the median of nine measured frames. The table shows selected costs in milliseconds for spherical Orthographic. Timing tiny line segments individually adds significant overhead, so the line totals come from the coarser run. A second run separated background and boundary sampling from the rest of the frame. The delivery builds used for comparison below omit all timing hooks.

| Work | Drag | Pan |
| --- | ---: | ---: |
| Fill bucket construction including earcut and subdivision | 48.78 | 0.00 |
| Fill drawing including screen projection, clipping and outlines | 49.45 | 49.27 |
| Line construction and drawing including vertex preparation | 69.12 | 54.35 |
| Loading paths for both kinds of bucket | 12.02 | 0.00 |
| Selecting bucket features | 0.18 | 0.00 |
| Projected tile masks | 1.01 | 0.99 |
| Checking grid smoothness | 0.74 | 0.25 |
| Building the inverse mesh | 3.70 | 3.67 |
| Solid background | 19.41 | 19.41 |
| Finding boundary pixels | 27.67 | 27.52 |

Earcut alone accounted for 11.14 ms during drag, included in the first row. In a separate trial we retained triangle indices per tile and layout for unrounded polygons with at least 32 points. We reused them across projection changes only after comparing the complete input coordinates and hole offsets. Drag took 229.6 → 221.2 ms (−4.1%), while pan took 155.4 → 154.9 ms (−0.3%). All 22 image pairs matched. Wasm capacity rose from 31.69 to 33.50 MiB during drag and from 34.31 to 36.31 MiB during pan. We left this cache out.

### Rendering changes

On spherical Orthographic, bound the distance from the center of each inverse mesh cell to the farthest corner in CRS units. Skip boundary sampling if the entire cell lies inside or outside the projected disk. The remaining cells retain the existing subpixel tests and neighbor selection. This change alone took drag from 232.4 to 209.3 ms and pan from 155.2 to 132.0 ms.

For a solid background, fill runs of interpolated cells, skip empty cells and use the original pixel sampler for the rest. This uses the same coverage decisions as the inverse mesh, including at polar cutoffs. It also helps other projections. Patterns still need coordinates.

To reproduce, compare `a5c209b` with both changes using the moving-center commands above. Each row shows the first process's medians and the paired percentage change in each of two processes. Memory is final Wasm linear memory capacity, unchanged in both comparisons.

| Projection | Motion | Before (ms) | After (ms) | Change | Repeat | Memory (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Orthographic | Drag | 231.8 | 189.7 | −18.0% | −18.2% | 31.69 |
| Orthographic | Pan | 154.3 | 113.1 | −26.6% | −26.9% | 34.31 |
| Azimuthal Equidistant | Drag | 274.7 | 256.3 | −6.9% | −7.3% | 16.38 |
| Azimuthal Equidistant | Pan | 162.9 | 143.2 | −12.0% | −11.6% | 17.13 |

All 88 world-view pairs and the 11 rotated horizon cases from the short-chord experiment matched byte for byte. Repeat the Berlin comparison at 1024 px with one view, 21 pairs after six warmups, both retention policies and five cameras. Across two processes all 540 pairs matched, with paired changes between −1.0% and +1.3%. This test shows no consistent city-view speedup. The Wasm module grew from 1,785,806 to 1,787,121 bytes with `gzip -9n` (+1,315 bytes).

## Empty cells at the edge of any projection

The measurements of the last two sections were made on a branch whose Azimuthal Equidistant and Orthographic code differs slightly from what was merged, so their absolute times differ from the table below.

The orthographic horizon test does not help other projections, whose empty cells still took up to 145 inverse projections each. For any projection, a cell is now skipped when its corners, edge midpoints and center are all outside the domain, as was already done for cells inside it. A test compares the boundary pixels with a check of every pixel in six projections, with a rotated and a zoomed out view of each.

The table compares `99088bb` with this change and those of the last two sections together, in median milliseconds. It uses the world views of "World views with thin lines from their center lines".

| View | Still | Pan | Center |
| --- | ---: | ---: | ---: |
| Orthographic, zoom 2.29 | 91 → 78 | 131 → 98 | 230 → 158 |
| Azimuthal Equidistant world, zoom 0.67 | 66 → 51 | 156 → 127 | 224 → 195 |
| Robinson world, zoom 1.3 | 78 → 63 | 116 → 77 | 177 → 143 |

The first frame of each replay is identical, and memory changes by at most 0.1 MiB.

## Reusing work when only the position changes

Two further changes start at `128bfdb`, which has the changes above.

The inverse mesh and the edge of the map of an Azimuthal Equidistant view use Vincenty's series too, within a few millimetres of GeographicLib. A test compares both on eight origins, up to and past the rim. Only drawing uses it: the public inverse still calls GeographicLib.

Polygons that cross the edge of the map are cut and triangulated on screen. This was repeated for every new camera. Moving the view within one CRS only shifts the result, so the renderer now shifts the cached points instead. It starts over when the resolution, bearing or CRS changes, on a globe, and in projections whose edge is infinitely far out, where the cut depends on the camera.

Times are median milliseconds of the same world views, each the first of two alternating runs. The machine was less busy than for the tables above, so compare only within this table.

| View | Motion | Before | Faster inverse | And shifted triangles |
| --- | --- | ---: | ---: | ---: |
| Orthographic | Pan | 67 | 67 | 56 |
| Azimuthal Equidistant world | Pan | 84 | 74 | 74 |
| Azimuthal Equidistant world | Center | 130 | 119 | 119 |
| Robinson world | Pan | | 52 | 49 |

## Bounding the midpoint check for projected fill triangles

After subdivision, a fill bucket checks whether any projected triangle edge deviates from its chord by more than a quarter of the chord length at the midpoint. In a spherical orthographic view the same bound as for short chords applies. For an edge of length d in Mercator radians, four times the midpoint error is at most R·d². The renderer skips projecting that midpoint only when a padded bound is smaller than the projected chord. It retains the original checks on ellipsoids, fitted cubics and polygons extending beyond the smoothness buffer. The triangle fold check still runs.

Compare `bec1b17` with this change. Use the Wasm build and 21 local demo tiles from the moving-center replay above. The benchmark runs at 1400 × 800 without symbols, alternates the two builds, and reports nine timed pairs after two warmups. For the limb cases the camera bearing increases by 17° per frame as the center moves between the equator, antimeridian and polar regions. Run each motion in a fresh Node process.

```sh
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles drag Orthographic
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles pan Orthographic
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles limb Orthographic
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles drag 54032
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles pan 54032
cargo test --locked -p ml2drender --lib orthographic_fill_bound_preserves_midpoint_decisions
```

| Spherical Orthographic | Median before (ms) | Median after (ms) | Median paired change |
| --- | ---: | ---: | ---: |
| Drag, first run | 113.6 | 104.0 | −8.17% |
| Drag, second run | 113.0 | 103.3 | −8.41% |
| Drag, third run | 124.4 | 114.1 | −8.21% |
| Rotated horizon, first run | 118.5 | 111.4 | −5.94% |
| Rotated horizon, second run | 118.5 | 110.5 | −6.71% |

A fixed-origin pan typically reuses fill buckets. Two pan runs measured −0.14% and −0.10%. Both builds ran much slower in another run (136.4 → 122.5 ms, paired change −7.08%). We could not establish a repeatable pan improvement. Azimuthal Equidistant measured +1.30% and +0.96% for drag and −0.96% for pan. The Berlin replay at 1024 px with one view, both tile policies and all five cameras ranged from −1.4% to +1.5% across two processes with 21 measured pairs after six warmups.

All 121 world-view pairs and 540 Berlin pairs matched RGBA byte for byte. Final Wasm linear memory capacity was unchanged, including 31.375 MiB for Orthographic drag. The module grew from 1,787,789 to 1,787,937 bytes with `gzip -9n` (+148 bytes). Compare timings within each pair of builds, as machine load varied across experiments.

Two separate thin-line trials were excluded. Switching scanline indices to pointer-sized integers and skipping single-point runs together slowed Orthographic pans by 3–4% against `764c7c3`. Forcing the join and segment rasterization functions inline against `bec1b17` saved 1–2% on those pans but increased the module by 250 compressed bytes and showed a 2.1% slowdown on the Berlin Web Mercator LRU run.

## Leaving out points of thin lines

A world view has far more line points than pixels. Panning the spherical Orthographic view above draws about 222,000 thin segments a frame. Of these, 82% are shorter than half a pixel and 67% shorter than a quarter. None are off screen. Each still costs a join and a few rows of clipping.

A projected view now leaves out points while the line stays within 0.05 px of all of them. That is slightly less than one unit of an 8192-unit tile drawn at 512 px. Ordinary Web Mercator is unchanged. One pass over the points is enough: it keeps the range of directions from the last kept point that pass close enough to every point since.

| Tolerance | Segments left, Orthographic | Azimuthal Equidistant | Robinson |
| --- | ---: | ---: | ---: |
| None | 222,314 | 61,408 | 189,292 |
| 0.005 px | 181,072 | 55,954 | 167,301 |
| 0.02 px | 148,550 | 54,576 | 158,042 |
| 0.05 px | 114,672 | 50,326 | 137,339 |
| 0.1 px | 83,012 | 44,144 | 109,477 |

These counts come from a temporary counter with a slower exhaustive search, so the renderer keeps slightly different numbers.

Times are median milliseconds at 1400 × 800, compared with `71ccb28`. Each is the median of three alternating runs of nine frames.

| View | Still | Pan | Center |
| --- | ---: | ---: | ---: |
| Orthographic, zoom 2.29 | 48.8 → 42.5 | 53.2 → 47.1 | 94.2 → 89.7 |
| Robinson world, zoom 1.3 | 39.1 → 37.2 | 46.8 → 44.9 | 93.9 → 90.2 |
| Azimuthal Equidistant world, zoom 0.67 | 33.4 → 32.7 | 69.0 → 68.4 | 117.1 → 117.3 |

A Berlin view at zoom 15 in EPSG:3035 and EPSG:8857 is identical and takes as long as before (11.5 ms in both). City tiles are drawn from their four corners there, without this step.

Over 12 panned frames, 0.75% of the pixels change in the Orthographic view, 0.46% in Robinson and 0.15% in Azimuthal Equidistant. At most 0.12% change by more than 16 of 255. Against a render at four times the resolution, the changed pixels are as close as before (mean error 11.5 for both in Orthographic, 14.8 before and 14.5 after in Robinson). At 0.1 px they are slightly further away.

A ring keeps all its points if fewer than three segments would be left. A first version did not do this, and small islands lost half of their outline. The module grew by 470 bytes with `gzip -9n` (1,804,742 to 1,805,212 bytes).

## Less work per point in Azimuthal Equidistant

A profile of the moving-center world view at `5bb091a` had two avoidable costs.

- Softening the edge of the map only asks whether a pixel is on it. This computed a longitude and latitude, and near the rim with GeographicLib. Its `hypot` uses a fused multiply-add, which wasm32 does in software, at about 11% of the frame. For this projection a point is on the map if its distance from the center is below the limit, so only that is tested now. Pixels are identical.
- The forward series repeated until its steps were below 1e-11 rad. Each step is smaller than the last by about the same factor. The renderer now stops at 1e-7 rad, scaled down near the antipode, and adds the rest from the ratio of the last two steps. The largest error against GeographicLib in the test grid is 1.4 mm, up from 1.1 mm. The test allows 5 mm.

Times are median milliseconds of the Azimuthal Equidistant world at 1400 × 800, zoom 0.67. Each is the median of three alternating runs of nine frames.

| Motion | Before | After |
| --- | ---: | ---: |
| Still | 32.0 | 29.5 |
| Pan | 67.3 | 43.8 |
| Center | 115.3 | 84.5 |

An earlier comparison of the steps gave 65 → 43 ms for pans and 108 → 86 ms for the moving center from the first change alone. Over 12 panned frames no channel differs by more than 1 of 255. Orthographic and Robinson frames are identical. The module grew by 599 bytes with `gzip -9n` (1,819,139 to 1,819,738 bytes). The public `forward` and `inverse` still use GeographicLib.

## Keeping projected points from build to draw

In a view whose center moves, every frame builds its fills and lines again. Counting projections in such a frame at `22b2211` gave 2.9 to 3.9 per distinct point. Densifying a path projects most of its points to test how the path bends, and the results were then thrown away. The fill build projected them again to find points off the map, and the draw projected them once more.

Paths now carry the projected points. Lines keep them for their first draw, which already stored them from then on. Fill buckets keep the points in the CRS, so later frames at any position only scale and shift them. Tiles smooth enough for a cheaper stand-in (a cubic or their four corners) do not keep any. The points are the exact results of the same function, so frames are identical.

Times are median milliseconds at 1400 × 800 with tiles retained. The builds took turns within each of 12 rounds, and the change is the median over the rounds.

| View | Still | Pan | Center |
| --- | ---: | ---: | ---: |
| Orthographic, zoom 2.29 | 42.0 → 40.8 (−2.7%) | 46.6 → 45.4 (−2.4%) | 88.3 → 88.5 (+0.4%) |
| Robinson world, zoom 1.3 | 36.1 → 33.7 (−6.3%) | 43.4 → 40.9 (−5.7%) | 89.0 → 80.6 (−9.2%) |
| Azimuthal Equidistant world, zoom 0.67 | 28.8 → 26.3 (−8.4%) | 44.9 → 42.2 (−6.0%) | 81.6 → 70.1 (−14.0%) |

The base is `d24557b`. Orthographic gains little because its projection is cheap and most of its edges are already known to be straight. The kept points take 16 bytes each. After the still frames the Wasm memory was 1.4 to 2.9 MiB larger (Orthographic 30.6 → 33.5 MiB, Robinson 17.8 → 19.2, Azimuthal Equidistant 12.9 → 14.5). After the center drag it was 2.9 MiB larger in Orthographic and 2.2 to 2.8 MiB smaller in the other two, where the heap grew at other moments.

Berlin at zoom 15 does not use the kept points. With the new loop inlined in `draw_fill`, its projected views took 1.7 to 3.8% longer in all six cases. Out of line, projected Web Mercator, EPSG:3035 and EPSG:8857 are within about 1% of before. The ordinary Web Mercator camera takes 0.1 ms longer (5.3 ms with tiles retained, +1.6 to 2.2%, and 9.3 ms without, +0.9 to 1.1%), while a second copy of the base differed by −2.2 to −0.3%. Frames are identical. The module grew by 3,030 bytes with `gzip -9n` (1,836,783 to 1,839,813 bytes).

A table of recent results in front of the projection was slower to pay off. It needed 8 MiB to take Azimuthal Equidistant from 95 to 72 ms, and did not help Orthographic or Robinson. About half of the projections that lines still make in the demo style are for a second layer of the same outlines, whose filter is written differently (`["all"]` and none).

## Storing projected points as f32 offsets

The kept points of fills and lines are now `f32` offsets from the first point on the map, 8 bytes each instead of 16. Lines already stored theirs before the section above. Polygons drawn from the edge cache no longer reserve unused points, which were 28% of the kept fill points in the Orthographic world.

Wasm memory in MiB, compared with `7167192`, for the same frames as above. The first column is `d24557b`, before fills kept any points.

| World view, after still frames | No fill points | f64 | f32 offsets |
| --- | ---: | ---: | ---: |
| Orthographic | 30.6 | 33.4 | 29.8 |
| Robinson | 17.8 | 19.2 | 17.6 |
| Azimuthal Equidistant | 12.9 | 14.5 | 12.8 |

After pans and center drags the totals depend on when the heap grows. Orthographic stayed 3.6 MiB lower (37.7 → 34.1) and Azimuthal Equidistant 0.2 to 1.7 MiB lower. Robinson went from 19.2 to 21.9 after the pans and from 24.2 to 21.9 after the drag.

World frames take 0.1 to 0.5 ms longer (0.1 to 1.5%). Berlin at zoom 15 in EPSG:8857 and the ordinary Web Mercator camera differ by less than 1% in most runs, in either direction depending on the order in which the builds were created. A single order had suggested 1 to 3%, so comparisons this small need both orders.

A test keeps fill points within a thousandth of a pixel of the exact projection. Such a shift decides a few ties at pixel centers differently. Over 12 panned frames of 1400 × 800, 19 to 33 pixels per frame change, mostly by 1 of 255. In all 12 frames together, 13 pixels change by more than 16 in Orthographic, 4 in Robinson and 1 in Azimuthal Equidistant. All but that last one stay within the colors of their neighbors. The module grew by 657 bytes with `gzip -9n` (1,839,813 to 1,840,470 bytes).

## Packing tile points of projected lines

Lines that keep projected points also keep their tile points, which later draws need for clipping and tile edges. Most are whole numbers, so buckets now store them as `i16` pairs, 4 bytes each instead of 16. Other values stay exact in a side array. Buckets with fewer than 32 points or more than a quarter of such values keep `f64`. Lines of the ordinary Web Mercator camera are unchanged, and so are tiles projected with the cubic approximation, which do not keep projected points from the build.

The base is `d13321c`. The MapLibre demo tiles at zoom 0 to 2 are drawn at 1400 × 800 with background, fills and lines but no symbols. Rust allocations come from separate builds that count them, everything else from ordinary Wasm builds. Memory is the maximum in MiB during pans.

| World view | Live, `f64` | Live, `i16` | Live, `f32` | Wasm, `f64` | Wasm, `i16` |
| --- | ---: | ---: | ---: | ---: | ---: |
| Orthographic | 15.45 | 12.16 | 13.25 | 33.3 | 25.4 |
| Robinson | 8.55 | 6.96 | 7.49 | 21.9 | 15.8 |
| Azimuthal Equidistant | 4.64 | 3.86 | 4.12 | 13.3 | 12.9 |

Storing the tile points as `f32` saved less and changed 230 pixels in 92 of 1,001 frames. With `i16` all 1,001 frames matched byte for byte.

Median paired time changes were −0.5 to +0.4% for Robinson and Azimuthal Equidistant, −0.9 to +0.3% for Berlin at zoom 15 in four projected CRSs and +0.1 to +0.2% for Berlin in the ordinary camera. Orthographic was 0.8% slower in two processes, but −0.1% for pans and +0.1% for center drags in a repeat with all four build orders. The module grew by 959 bytes with `gzip -9n` (1,840,470 to 1,841,429 bytes).

## Filling projected polygons from their rings

A projected fill triangulated each polygon, subdivided the triangles, checked their edges for bends and drew them one by one. Moving the center repeated all of it. A solid fill now scans the projected rings instead, as globes already do from a boundary that they take from the triangles. A pattern triangulates the projected rings when it is first drawn.

This holds if the polygon's inside projects to the inside of its projected rings. The bucket requires that every ring point is on the map, that no ring edge jumps (the midpoint test the triangles had) and that every ring keeps its direction. A ring around a singularity, such as the antipode of an azimuthal projection, turns over. The projection also has to be one-to-one. Transverse Mercator, Oblique Mercator, Krovak, Cassini, polyconic and Colombia Urban keep the triangles: far from its center, a Cassini map folds over itself, and an earlier version filled too much there. Polygons cut by the edge of the map are still triangulated on screen. Those that reach into the part of the world a zoom 0 tile repeats, or that `fill-translate` moves, now take that path too.

The table compares `b2c8622` with this change before it was rebased and patterns were adjusted, in median milliseconds over 16 frames. It uses the MapLibre demo tiles at zoom 0 to 2, 1400 × 800, without symbols. The opposite build order gave the same results within 1.1 ms.

| World view | Still | Pan | Center drag |
| --- | ---: | ---: | ---: |
| Orthographic | 40.7 → 35.1 | 45.2 → 39.6 | 89.1 → 71.6 |
| Robinson | 34.0 → 28.5 | 40.7 → 35.6 | 81.2 → 63.0 |
| Azimuthal Equidistant | 27.3 → 25.9 | 43.3 → 41.7 | 72.9 → 65.1 |

A repeat of the final version against `671f41c` on a busy machine showed similar gains for Orthographic and Robinson, but was too noisy for Azimuthal Equidistant and for the city views. Before the rebase, Berlin at zoom 15 changed by less than 2% in EPSG:3857 and by less than 1% in the ordinary camera, averaged over both orders. All city frames are identical.

Wasm memory after still frames is 0.7 to 1.7 MiB lower. After pans and center drags it depends on when the heap grows, from 5.0 MiB lower (Azimuthal Equidistant) to 3.5 MiB higher (Robinson). The module grew by 2,008 bytes with `gzip -9n` (1,902,685 to 1,904,693 bytes).

Every projection of the browser demo was drawn at two zooms and up to six centers, including near the poles and the antimeridian. In 530 frames of 600 × 500, 544 pixels changed, 54 of them by more than 32 of 255. With `fill-translate` at zoom 0, up to 848 pixels of a frame change beside the cut of the map, where moved polygons can leave a gap. Polygons that cross the cut already left one.
