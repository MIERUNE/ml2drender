---
type: Measurement
title: "World and perspective projections against PROJ 9.9"
status: stable
---

# World and perspective projections against PROJ 9.9

Hammer, Aitoff, Eckert IV, Eckert VI, Gnomonic and Vertical Perspective passed 5,832 coordinate checks against PROJ 9.9.0. The test reads nine PROJJSON definitions from `projinfo` and compares a 36 × 18 grid for each definition against the `proj` command. It covers spherical and ellipsoidal Gnomonic, two viewpoint heights for spherical Vertical Perspective, and nonzero longitude and false offsets in all cases. Hammer uses its standard parameters.

For visible points, the forward coordinate tolerance in metres is `1e-6 + 1e-12 * max(abs(x), abs(y))`. The inverse projects the reference coordinates back to within 1e-8 degrees of the input. For points outside the visible region, the test checks that the renderer rejects them too. The Wasm test draws a point at 45°E, 50°N in each projection and checks the center pixel and a transparent corner against a viewport centered on the reference coordinates. This checks placement of a point, not the shape of features crossing the horizon.

## Reproduction

Run the grid test with PROJ 9.9 on the path. It is optional in the regular test suite. The fixed reference cases run without PROJ.

```sh
cargo test --locked -p ml2d-projection --lib compare_world_and_perspective_grids_with_proj -- --ignored
```

With Rust 1.100.1 and the wasm profile, the gzipped module grew from 1,757,639 bytes on `e960d56` to 1,761,015 bytes with the six methods (+3,376 bytes, 0.19%). Run the build and size check on each revision, then run the rendering test on the revision with the new projections.

```sh
cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
gzip -9nc "$wasm" | wc -c
cp "$wasm" packages/ml2drender/wasm/
node packages/ml2drender/tests/projected-view.ts
```

## Transverse Mercator and geostationary follow-up

The following measurements compare forward coordinates on macOS arm64 with Rust 1.100.1. Errors are Euclidean distances on the projected plane in nanometres. They describe the samples below. They do not bound the error across the full projection domain.

| Transverse Mercator | Median | Maximum | RMS |
| --- | ---: | ---: | ---: |
| ml2drender `52cff12` | 1.29 | 63,967.11 | 10,507.47 |
| Exact poles and reordered radius calculation | 0.63 | 3.16 | 1.04 |
| geographiclib-rs PR 76 at `4f1d542` | 0.45 | 2.13 | 0.85 |

Use all 84 rows of the [TMcoords excerpt](https://github.com/ciscorn/geographiclib-rs/blob/4f1d542edc1d7d1ae830b4f7904c9ccff35faba2/test_fixtures/TMcoords-excerpt.dat) from [Karney's test data](https://geographiclib.sourceforge.io/tm.html). Parse latitude and longitude as f64, project with WGS84, central meridian 0°, scale 0.9996 and no false offsets, and compare the two output coordinates with columns 3 and 4 using 48-digit decimal arithmetic. The old clamp displaced points extremely close to the poles. Both new implementations also give the same northing at 90° (9,997,964.943020998 m). The projected grid still stops at ±90° from the central meridian.

| Geostationary Satellite | Median | Maximum | RMS |
| --- | ---: | ---: | ---: |
| ml2drender `52cff12` | 0.56 | 1.99 | 0.72 |
| Direct ellipsoid surface coordinates | 0.51 | 2.60 | 0.72 |

For both sweep axes, use WGS84, longitude of origin 0° and satellite height 35,785,831 m. Sample both angles from −85° to 85° in steps of 5°. The two versions agree on visibility and yield 1,914 visible samples combined. For the reference, evaluate the ellipsoid coordinates at zero height in metres at 48 decimal digits. With satellite-relative distances `u = a + h − X`, `v = Y`, `w = Z`, use `h × (atan(v / hypot(u,w)), atan(w / u))` for sweep X and `h × (atan(v / u), atan(w / hypot(u,v)))` for sweep Y.

A separate forward-only timing on a 256 × 256 cell-centered grid spanning ±90° in both angles, including hidden points, took 22.92 → 13.48 ns per input on arm64 and 48.81 → 20.79 ns on Wasm in Node 24.22.1. Use sweep Y, precompute input radians, sum both finite output coordinates, warm up five times and take the median of 15 passes alternating implementation order. Build with optimization level 3, LTO, one codegen unit and SIMD128 for Wasm. Frame time was not measured. The gzipped Wasm size with both projection changes was 1,761,280 bytes (+265 bytes from `52cff12`).

Run the fixed coordinate, horizon and row cache tests and the Wasm placement test with the module built above.

```sh
cargo test --locked -p ml2d-projection --lib
cargo test --locked -p ml2drender --lib projection::tests
node packages/ml2drender/tests/projected-view.ts
```

## Extraction into ml2d-projection

Compared with `f03c0a1`, the Wasm package grew from 1,761,280 to 1,762,497 bytes with the same build and gzip commands (+1,217 bytes). On macOS arm64 with Rust 1.100.1 and Node 24.22.1, time per point in the [projection batch benchmark](wasm-projection-rows.md) changed by −3.1% across the 12 cases. Individual changes ranged from −4.1% to −0.5%. This measures coordinate batches only. Code placement can affect these small differences.

For reproduction, use the two revisions' own `projection_rows` examples, with the WASI build and alternating order in the linked benchmark. Discard the warm-up pair. For each case take the median ratio of new to old nanoseconds per point over 12 pairs, then report the median of the 12 case ratios. Both versions passed the example's comparison of batched and scalar output.

All 23 Wasm frames matched byte for byte. To repeat the comparison, run `packages/ml2drender/tests/projected-view.ts` against each module and compare the RGBA arrays for the nine PROJ reference points and the two Web Mercator views (`image` and `turned`). For the other 12 frames, initialize the same two-point style with `projection: {type: 'globe'}` and call `renderView` at the test center, 256 × 256 pixels, zooms 0, 1, 2, 4, 5.5 and 7, with bearings 0° and 37°. This small fixture checks projection and camera integration.
