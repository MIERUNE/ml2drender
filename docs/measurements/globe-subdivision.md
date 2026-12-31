---
type: Measurement
title: "Globe fill and line subdivision"
status: stable
---

# Globe fill and line subdivision

Base: the globe outline change (`docs/measurements/globe-limb.md`) on `c1843ca`, fixtures at MapLibre GL JS `e99b5ba`.

MapLibre GL JS splits a globe's fill rings and lines where they cross the lines of a grid in the tile (`subdivideVertexLine`) and draws the pieces straight. The grid has 128 cells a side for fills and 512 for lines at tile zoom 0, halved each zoom down to 2 and 1 (`granularitySettingsGlobe`). The render tests compare with those chords. Splitting by the projected bend instead draws the curve more closely than GL JS where its grid is coarse, and less closely where its grid is fine, and both differ from its images along the edges.

On a globe, rings and lines are now split on the same grid, with the crossings rounded as GL JS rounds them, and no further split for the bend. The map's edge is still found on each piece. Other projected views keep the adaptive split.

## Results

`pnpm test:render` on both revisions:

| | Pass | Fail | Skip |
|---|---:|---:|---:|
| Globe outline change | 1,162 | 19 | 696 |
| This change | 1,166 | 15 | 696 |

Four globe tests now pass:

| Test | Before | After | Allowed |
|---|---:|---:|---:|
| `antimeridian-overdraw/geojson-crossing-z0` | 0.00029 | 0.00025 | 0.00025 |
| `antimeridian-overdraw/geojson-crossing-z3` | 0.00027 | 0.00020 | 0.00025 |
| `antimeridian-overdraw/wide-band-pole-view` | 0.00027 | 0.00019 | 0.00025 |
| `fill-planet-pole-top` | 0.00061 | 0.00008 | 0.00025 |

`geojson-crossing-z0` passes at 0.000248, just under the limit. `antimeridian-overdraw/vector-tiles-z0` improved from 0.00048 to 0.00034 and still fails. No test changed from pass to fail and no passing globe test has a larger difference. 23 recorded hashes changed, all of globe views. The 11 projected snapshots are unchanged.

The six globe tests that still fail: `vector-tiles-z0`, `background-pattern`, `icon-text-translate-viewport`, `image-non-parallelogram`, `raster-planet` and `raster-pole`.

## Cost

First render of the 46 globe render tests that run, native release build on an Apple M-series CPU, the minimum of five alternating rounds of `ML2D_VERIFY_REUSE=1 ml2drender render-tests globe` (`first_us` in `target/test-report/render/reuse.json`), summed:

| Tests | Before ms | After ms | Change |
|---|---:|---:|---:|
| All 46 | 505.1 | 643.9 | +27.5% |
| 19 with a fill layer | 316.8 | 453.9 | +43.3% |
| 16 with a line layer | 243.5 | 368.4 | +51.3% |
| 21 with neither | 133.8 | 133.2 | -0.4% |

The tests with a line layer also fill the planet. The time goes to the triangles inside fills, not to the rings: `fill-planet-solid` has 1,040 ring points and 472,100 triangles before, 2,064 and 892,978 after. Ring points on the grid give the triangulation more thin triangles, and each is split along its long edges. Keeping only the grid crossings that move the projected outline by over 0.06 pixels did not reduce the time and lost a test. This initial run covered native builds only.

## After the pruned fill subdivision

Merged with `2c256e0`, which skips or prunes the triangles inside fills that leave the map (`docs/measurements/projected-fill-pruning.md`). The results are the same: 1,166 pass, 15 fail, 696 skip, the same four tests gained and the same six globe tests failing. `geojson-crossing-z0` still passes at 0.000248. `vector-tiles-z0` is at 0.00042 (0.00048 before this change, 0.00058 on `2c256e0`). Core tests: 232 passed.

First render of the 46 globe tests, the minimum of six alternating rounds, summed, against `2c256e0` itself:

| Tests | `2c256e0` ms | Outline change ms | This change ms | Change from `2c256e0` |
|---|---:|---:|---:|---:|
| All 46 | 335.1 | 341.7 | 356.0 | +6.2% |
| 12 named for a fill or a GeoJSON source | 124.7 | 125.7 | 130.1 | +4.3% |
| 10 named for a line | 63.2 | 65.7 | 73.9 | +17.0% |

The groups are by test name here, not by layer type as above. The largest remaining costs are `fill-layer-opacity/globe` (9.8 to 15.7 ms), `fill-planet-pole-top` (14.3 to 21.5 ms) and `line-spiral` (6.1 to 8.5 ms).

## WASM SIMD with the zoom 3 outline

First render of the same 46 globe fixtures after extending the outline mesh through zoom 3. Each time is the median of nine sums. Each percentage is the median of the nine paired percentage changes.

| Build | Thread CPU ms | Change from main |
|---|---:|---:|
| Main (`2c256e0`) | 665.48 | baseline |
| Outline only (`b6d9184`) | 656.69 | −1.21% |
| Outline and subdivision | 684.27 | +2.88% |

Subdivision adds 4.09% relative to the outline alone. This measures first renders with local resources. It excludes module compilation, renderer initialization and browser compositing. The small difference between main and the outline alone may be noise.

To reproduce with Rust 1.100 and Node 26.13, build each checkout with `cargo build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm`. Run `ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests globe` after building the release CLI. Use the 46 keys in `target/test-report/render/reuse.json` in file order. For each style, use the local fetch handler and standard view from `scripts/compare-wasm.ts`. Compile the modules once. For each fixture and round start with build `(fixture_index + round_index) % 3` in table order and cycle through all three. Initialize a fresh MapRenderer for each run with a cloned style. Sum user and system time from `process.threadCpuUsage()` around the first `await renderer.renderView(view)`. Discard the first of ten rounds.

The native suite after the outline update still gains four tests over the outline alone with no new failures. All 1181 in-scope cases passed the reuse check. Core tests now pass 233 with two ignored.

## After safety hardening and optimization

After merging #126 (`2822ac1`) into this branch, we added:

- Finite-value, rounding-unit, strict-progress, and iteration/vertex-count bounds to `grid_crossings`.
- Polar triangle pruning in `subdivide` (skipping triangles that touch a polar boundary at only one vertex and have no vertex beyond it).
- Sound `tol == INFINITY` visibility fast paths via `globe_safe_radius_sq` (bounding the Mercator segment's spherical arc length by `2π d` so any segment whose endpoints both lie at least `π d` inside the horizon cannot cross it), plus vertex/edge projection caching in `subdivide` and `FillBucket`.
- Precomputed longitude trig and row-band skipping in `globe_limb_mesh`, and a `LatitudeCache` (`tanh`/`sech` Gudermannian) fast path for pure globes in `project_world_row`.

First render of the 46 globe tests on macOS arm64, native release build, 10 alternating rounds of `ML2D_VERIFY_REUSE=1 ml2drender render-tests globe` (after one warmup round per binary), summing `first_us` from `target/test-report/render/reuse.json`:

| Build | Median sum ms | Min sum ms | Paired median vs #126 |
|---|---:|---:|---:|
| #126 (`2822ac1`) | 349.72 | 347.45 | baseline |
| #128 before optimization (`cb265a1`, 6 rounds) | 362.14 | 360.82 | +4.76% |
| #128 after optimization (10 rounds) | 343.84 | 341.57 | −1.61% |

The full native suite still passes 1,155 / fails 15 / skips 696 (11/11 projected snapshots pass, 1,181/1,181 renderer reuse checks pass), and core unit tests pass 235 (2 ignored).

## Solid fills without triangles

A solid fill on a pure globe was already scanned from its projected outline where that stayed intact, but the bucket still triangulated the polygon and divided the triangles to find out. In a first render of VersaTiles at z6 this took a fifth of the instructions.

`MeshProjection::rings_hold` now checks the ring edges alone: they are in view, no longer than a divided triangle's edge, do not bend, and the rings do not turn over. `RingCheck` ([Polygon scans for opaque fills](fill-polygon-scan.md)) shows that they neither cross nor overlap. The bucket then stores the rings as the outline and no triangles. Patterns and the tiles next to a pole still get triangles, as does whatever fails these checks. Buckets are shared between layers with the same geometry, so a pattern can still meet a polygon without triangles. It uses `edge_triangles`, like a polygon cut by the horizon.

VersaTiles at 13.4° E, 52.52° N, 800 × 600, compared with c5c5f3d0 (WASM, Node, medians of 21 first renders, memory after one render):

| View | Before | After |
| --- | ---: | ---: |
| z6, CPU time | 77.1 ms | 63.2 ms |
| z4.2, CPU time | 80.1 ms | 52.3 ms |
| z6, instructions | 1,116 M | 896 M |
| z6, linear memory | 19.7 MiB | 17.6 MiB |
| z4.2, linear memory | 21.3 MiB | 22.8 MiB |

Repeated renders take the same time. Mercator views do not use this path. WASM gzip -9nc grew from 2,061,265 to 2,063,449 bytes (+2,184).

Of 84 globe views (seven public styles, three centers, z1.3 to 5.5), 62 are identical. The largest difference is 115 pixels at z4.2 in the Pacific, where a dashed line of gaps in the ocean has gone. The others differ in up to 42 pixels. The five of them that were inspected differ by about a pixel along coasts.
