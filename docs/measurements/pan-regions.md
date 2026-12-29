---
type: Measurement
title: Pixel reuse and feature counts during a pan
status: stable
---

# Pixel reuse and feature counts during a pan

Two controls for [spatial invalidation](../issues/spatial-invalidation.md) isolate different costs. The Berlin replay checks whether translated pixels match a fresh draw. The point replay measures how much work remains when drawing a narrow viewport still visits a dense tile. Both controls predate incremental rendering. The [progressive replay](#progressive-pans-with-labels) below compares two builds with full-size outputs.

## Can the background move intact?

Use the [continuous replay](continuous-replay.md) Berlin fixtures at z15.25, 1660 × 1440 physical pixels, DPR 1 and zero bearing. Draw Bright twice, once with all layers and once with the style truncated before its first symbol. After 15 warm-up frames and a 300 ms advance of the animation clock, measure three sequences of 12 eastward steps of eight pixels. Compare each frame in the first sequence with its predecessor shifted left, excluding the newly exposed strip.

| Style | Initial p50 / p95 (ms) | Repeat p50 / p95 (ms) | Nonidentical overlaps |
| --- | ---: | ---: | ---: |
| Bright | 14.11 / 15.32 | 12.75 / 15.95 | 6 of 12 |
| Below first symbol | 11.40 / 12.62 | 10.43 / 11.01 | 6 of 12 |

Each nonidentical overlap differed at one pixel by at most one unit per channel. The discrepancy survives removing all symbols. The cause is open. Reusing the overlapping pixels would fail a byte comparison even for these integer translations. For a separate 8.5 px move compared with an 8 px shift, 432,766 background pixels differed. Rounding the shift can change a large part of the frame.

The two timings come from separate styles. Removing layers can change rendering passes, so subtracting one time from the other cannot isolate label cost. The savings from [stationary fades](stationary-fades.md) also do not predict pan performance.

## How much work remains in an exposed strip?

Generate a deterministic MVT at 14/8802/5374 with separate point features. Render circles of radius 3 px and opacity 0.65 at z14.95 and DPR 1. Alternate the order of three views over 40 samples each after eight warm-ups. Horizontal offsets cycle through 8, 16, 24 and 32 px.

| Points in tile | View | Points supplied | Initial p50 / p95 (ms) | Repeat p50 / p95 (ms) |
| ---: | --- | ---: | ---: | ---: |
| 10,000 | 896 × 896 | 10,000 | 4.07 / 4.37 | 3.70 / 4.01 |
| 10,000 | 8 × 896 | 10,000 | 0.70 / 0.75 | 0.68 / 0.72 |
| 10,000 | 8 × 896 | 421 | 0.09 / 0.12 | 0.08 / 0.10 |
| 100,000 | 896 × 896 | 100,000 | 38.46 / 40.93 | 35.99 / 36.35 |
| 100,000 | 8 × 896 | 100,000 | 6.72 / 6.85 | 6.78 / 6.92 |
| 100,000 | 8 × 896 | 4,254 | 0.72 / 0.76 | 0.67 / 0.71 |

The narrow views render the rightmost eight columns as a separate output. For each offset and density both versions matched the full image crop byte for byte. The smallest input is a **different tile prepared before timing**. It contains the union of candidates for all four strips, padded by four pixels on either side and kept in source order.

The narrow view also returns fewer bytes. No measurement charges for a live index lookup, shifting retained pixels, rebuilding a query index or presenting a composed frame. The 0.67 ms result therefore cannot be used as a frame time. The next test needs the original tile and a full-size output.

## Reproduction

The [replay script](pan-regions.ts) produced the repeat column on macOS arm64, Node 26.13.0 and SIMD Wasm at `99088bb`. The initial column used exploratory scripts with the same camera and point generator. Use that revision with the replay file copied to `docs/measurements/`. From the repository root with dependencies installed and the render fixtures available, run

```sh
cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown
node docs/measurements/pan-regions.ts
```

Both tests retain buckets and advance the renderer clock by 16.67 ms per draw. Nearest-rank times cover the awaited `renderView` call through RGBA delivery in Node. Worker messaging, live I/O and screen presentation are excluded. The Berlin loader uses the same Noto Sans Regular substitution as the continuous benchmark. These checks cover one zoom and density per scene and no concurrent edits.

## Progressive pans with labels

The [labeled replay](pan-symbols.ts) compares the Wasm build at `cb186cb6` with the initial progressive pan changes, before the direct pixel input below, on macOS arm64 and Node 26.13.0. Both renderers use the same camera, data and clock. Each row covers 80 frames at z15.25 and 1660 × 1440 output pixels. All 400 pairs matched in RGBA, loading status and fade status. The timed samples are the 36 eastward steps of eight output pixels. The comparison also covers warm-up, reversals, diagonal motion and a fractional final position.

| Scene | DPR | Fade (ms) | p50 before → after (ms) | p95 before → after (ms) | Wasm memory before → after (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 circles and 40 text anchors | 2 | 180 | 5.14 → 1.94 | 5.71 → 5.87 | 22.31 → 31.44 |
| Bright, solid fills and symbols | 1 | 180 | 8.98 → 3.94 | 10.12 → 9.65 | 22.38 → 31.50 |
| Bright, solid fills and symbols | 2 | 180 | 5.42 → 2.78 | 5.88 → 6.21 | 17.69 → 26.81 |
| Bright, solid fills and symbols | 1 | 0 | 8.67 → 3.58 | 9.37 → 9.39 | 22.38 → 31.50 |
| Bright, original layers | 1 | 180 | 15.42 → 15.26 | 23.68 → 24.06 | 25.75 → 25.75 |

The simplified Bright removes lines and patterned fills and disables fill antialiasing. The original layers use the full redraw path. Their p95 difference in this single run does not establish a speedup. The loader substitutes Noto Sans Regular and 1× sprites when fixtures are missing. Memory is the size of each Wasm linear memory after the run. One retained premultiplied background at this resolution occupies 9.12 MiB. The candidate Wasm grew by 9,814 bytes before compression.

In an earlier trial that allowed lines, one road pixel differed by one channel level in 11 diagonal frames at DPR 1. In another trial, the point replay differed at the rim of a circle after a 24-pixel move. The center projected about 3.7 × 10⁻⁹ pixels short. That version of the progressive path rejected lines and nonintegral projected shifts. The renderer can still retain a freshly drawn background for the next move.

A separate Chrome check used 10,000 circles without labels at 496 × 384 CSS pixels, DPR 2. Both versions used the candidate Wasm. A 900 ms pan moved by (145.32, 56.27) CSS pixels. With snapping, all 93 and 94 moving draws requested whole-pixel shifts within 0.0001 pixels, but only 19 and 23 renders finished within 2 ms. The two unsnapped runs made 109 and 107 draws, none under 2 ms. Mean worker time fell from 5.41 to 4.57 ms and from 5.38 to 4.40 ms. Medians stayed at 5.4 ms in the first pair and went from 5.4 to 5.5 ms in the second. The final center matched exactly. These timings exclude presentation, and a fast draw is only a proxy for reuse.

To repeat the Node comparison, build each checkout separately with the same toolchain and store the two binaries at distinct paths. Run the replay from the candidate checkout with the render fixtures installed.

```sh
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
node docs/measurements/pan-symbols.ts "$BASE_WASM" "$CANDIDATE_WASM"
```

## Direct output pixel pans

This first experiment kept the center in CSS pixels. The [follow-up](#fractional-dpr-and-road-edges) changes the order of scaling and translation.

The continuous demo passes a gesture origin and cumulative integer displacement in output pixels to Wasm. The renderer projects the origin once per sample and offsets that position directly. Skipping samples does not change the next position. The last frame uses the exact logical camera, even if its longitude and latitude match the previous request.

In Chrome, the same 10,000-circle scene without labels at DPR 2 used a 496 × 384 CSS pixel viewport at (13.405, 52.52), z15.25. Four runs repeated a 900 ms diagonal pan by (145.32, 56.27) CSS pixels. The order was round trip, direct, direct, round trip, all with the same Wasm. The round trip converts the snapped position to longitude and latitude before sending it to the worker. Times cover worker rendering during motion and exclude bitmap transfer and presentation.

| Camera input | Moving draws per run | p50 (ms) | p95 (ms) |
| --- | ---: | ---: | ---: |
| Round trip | 95, 95 | 5.8, 5.8 | 6.5, 6.3 |
| Direct pixels | 96, 96 | 0.6, 0.6 | 1.0, 0.9 |

The Node replay counts scrolls independently using the frame update's predecessor. It samples that diagonal at 63 evenly spaced steps and forces a fresh reference draw by changing the viewport between samples. At DPR 1 and 2 the renderer reused all 62 steps after the first move. At DPR 1.5 the first prototype reused none. The [revised transform](#fractional-dpr-and-road-edges) below fixes this. Dividing a whole output pixel by 1.5 can leave a fractional CSS displacement that fails the exact shift check. All 195 frames across the three ratios matched the reference, including the initial and settled frames.

For the labeled scenes above, use the candidate twice with the same direct input. A transparent background layer after the symbols forces full rendering in the reference. All 400 pairs matched in RGBA and in loading and fade status. A separate run through ordinary `renderView` also matched the baseline in all 400 pairs.

| Scene | DPR | Fade (ms) | p50 full → reuse (ms) | p95 full → reuse (ms) | Wasm memory full → reuse (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 circles and 40 text anchors | 2 | 180 | 5.38 → 1.04 | 5.98 → 1.58 | 22.31 → 31.44 |
| Bright, solid fills and symbols | 1 | 180 | 9.64 → 3.58 | 10.75 → 4.28 | 22.38 → 31.50 |
| Bright, solid fills and symbols | 2 | 180 | 6.23 → 2.71 | 7.72 → 4.41 | 17.69 → 26.81 |
| Bright, solid fills and symbols | 1 | 0 | 9.55 → 3.41 | 10.13 → 4.10 | 22.38 → 31.50 |
| Bright, original layers | 1 | 180 | 15.15 → 15.12 | 18.57 → 19.59 | 25.75 → 25.75 |

These are single-run timings. Absolute times varied under load. This first prototype still redrew the original road map in full. The direct input added 1,565 bytes to the initial experiment, for a total increase of 11,379 bytes over `cb186cb6` before compression. Repeat both Node checks with the builds described above.

```sh
node docs/measurements/pan-symbols.ts "$BASE_WASM" "$CANDIDATE_WASM"
node docs/measurements/pan-symbols.ts --direct "$CANDIDATE_WASM"
```

## Fractional DPR and road edges

Keeping the gesture origin fixed and applying the integer displacement **after** scaling makes the translation independent of whether one device pixel has an exact CSS representation. In the diagonal replay, DPR 1, 1.25, 1.5 and 2 each reused 62 of 62 eligible steps. All 260 frames matched fresh renders. In Chrome at DPR 1.5 the same 10,000-point pan took 4.2 → 0.5 ms at p50 and 4.4 → 0.7 ms at p95 in both pairs, comparing the first direct build above with this one. All four runs ended at the requested center.

Two additional changes let the browser scroll Bright's background below its symbol layers.

- At z15.25 and DPR 1, allowing roads produced a one-channel difference in 11 diagonal frames. Drawing only lines reproduced it. A thin segment accumulated distances in single precision from the start of a clipped row. During direct pans, each pixel now computes its distance from the segment itself.
- At z16 and DPR 1, outlines still differed in 21 frames of a shorter replay. The fill-only replay reproduced this and lines alone matched. On a pixel boundary, translating before rounding could move the outline by one pixel. Solid and patterned outlines now resolve the tie in the gesture's original coordinates.

After porting the experiment to `6ee003c8`, we reran the Node 26.13.0 replay on macOS arm64. The table uses the same 36 eastward steps as above with original Bright layers, including roads, water patterns and labels. The reference draws the full view using the **same direct pan transform**. Integer CSS dimensions round the target output width to 1661 pixels at DPR 1.5. Times are for Node through Wasm RGBA delivery. Memory is the final Wasm linear memory for each renderer.

| Zoom | DPR | p50 full → reuse (ms) | p95 full → reuse (ms) | Memory full → reuse (MiB) |
| ---: | ---: | ---: | ---: | ---: |
| 15.25 | 1 | 17.54 → 3.96 | 21.67 → 4.96 | 25.75 → 34.88 |
| 15.25 | 1.25 | 12.59 → 3.09 | 14.07 → 12.47 | 20.50 → 36.38 |
| 15.25 | 1.5 | 11.12 → 3.11 | 13.40 → 11.79 | 18.00 → 27.13 |
| 15.25 | 2 | 9.76 → 2.87 | 10.55 → 3.44 | 18.00 → 27.13 |
| 16 | 1 | 11.33 → 4.54 | 16.07 → 5.29 | 20.50 → 29.63 |
| 16 | 2 | 7.26 → 3.00 | 9.36 → 3.75 | 24.81 → 27.13 |

At z15.25 the tile cover changes at 72 pixels east for DPR 1.25 and 88 for DPR 1.5. A separate run without the symbol layers showed the missing predecessor at exactly that step in all three sequences. This accounts for a slow frame in each sequence even though the median improved. The retained background itself costs about 9.12 MiB. Wasm memory can grow by more when other allocations move. The Wasm binary grew from 5,155,295 bytes at `6ee003c8` to 5,165,219 bytes before compression (+9,924 bytes).

The expanded replay compares 80 frames for each combination of seven zooms (15, 15.25, 15.5, 16, 16.75, 17 and 17.33) and four DPRs. All 2,240 original Bright pairs matched in RGBA, loading and fade status. Ordinary `renderView` matched `6ee003c8` for all 400 pairs of the original five cases. Run from the candidate checkout with the same fixtures and build commands as above.

```sh
node docs/measurements/pan-symbols.ts --direct "$CANDIDATE_WASM" --matrix
```

The comparison against a fresh draw isolates errors from **reuse**. Changing the pan transform itself changes some moving frames relative to the previous experimental build. In a separate full-versus-full comparison at z16 and DPR 1.5, the largest difference involved 1,932 of 2,391,840 pixels in a frame, with a maximum channel delta of 35. The fill-only run reproduced the sensitivity. Returning to the unsnapped camera at rest removed the difference. Keep the direct input experimental and confined to navigation.

## Crossing tile boundaries

The previous replay exposed a long frame each time the view gained or lost a tile. A second experiment compares `b268999e` with a build that expands the repainted strips at those edges. Both renderers receive the same direct pan input. These numbers measure Wasm rendering through RGBA delivery in Node 26.13.0 on macOS arm64. The local fixtures do not model network latency or presentation.

Each run uses original Bright at z15.25 and the output dimensions above. It repeats twelve eastward steps of eight physical pixels twelve times. The view crosses a boundary once per pass, at step 9 for DPR 1.25 and step 11 for DPR 1.5. The table reports the median of three runs for each statistic. The p50 and p95 columns include all 144 timed steps per run. The crossing column uses just the twelve boundary steps.

| DPR | p50 (ms) | p95 (ms) | Crossing median (ms) | First crossing (ms) | Wasm memory (MiB) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1.25 | 3.23 → 3.19 | 12.52 → 3.72 | 12.65 → 3.37 | 13.23 → 3.31 | 36.38 → 36.38 |
| 1.5 | 3.06 → 3.12 | 11.43 → 3.58 | 11.47 → 3.30 | 16.48 → 8.41 | 27.13 → 27.13 |

At DPR 1.5 the first crossing requested five glyph ranges. Expanding the strips alone left two slow frames because a glyph preview discarded the background. The renderer now keeps a valid background during a direct pan when only glyphs are missing. It still places labels again on delivery. The first crossing remains more expensive than subsequent ones. The Wasm binary grew by 2,232 bytes before compression over `b268999e`.

The crossing replay also compares against full draws at the same positions. All 394 pairs matched in RGBA, loading and fade status. A second replay puts each corner of a smaller viewport near the intersection of the four Berlin tiles. It crosses edges separately and together, reverses direction and ends with an unsnapped view. All 1,040 pairs matched at four zooms and four DPRs. The seven-zoom Bright matrix still matched on all 2,240 pairs.

Build both binaries as above. Use the `b268999e` build as `BASE_WASM` and run from the candidate checkout.

```sh
node docs/measurements/pan-symbols.ts "$BASE_WASM" "$CANDIDATE_WASM" --crossings
node docs/measurements/pan-symbols.ts --direct "$CANDIDATE_WASM" --crossings
node docs/measurements/pan-symbols.ts --direct "$CANDIDATE_WASM" --corners
```

## MapSession and canvas drag replay

On 2026-12-29, the opt-in session experiment used a fixed gesture origin in `attachMapCanvas` and sent each applied center as a cumulative displacement in physical pixels. Set `pixelPan: true` on the canvas controller to use it for north-up Mercator drags and their inertia. A host driving a direct or worker session can call `session.render(now, { panOrigin: startView })` while moving, then call `session.render(now)` once at rest even if the latest submission was unchanged.

During the gesture, the displayed center may differ from the requested position by up to half an output pixel on each axis. The presented view retains the requested camera. Projection, unprojection and feature picking use the displayed camera. Rotation, margin, a changed zoom or viewport, other projections and older Wasm builds without the effective center export use the ordinary camera.

### Measurements

The [canvas replay](map-session/pixel-pan.mjs) uses 10,000 GeoJSON points without labels, a 496 × 384 CSS pixel canvas at z15.25 and a drag of (145.32, 56.27) CSS pixels over 63 pointer moves. Both modes enable immutable snapshots and host pixel buffer reuse. Tests used macOS arm64, headless Chrome 159 and the same local SIMD Wasm build based on `9695173`. Two ABBA runs per case gave four trials per mode. Each entry is the median of that mode's four per-trial percentiles, in milliseconds.

| DPR | Picking | Ordinary p50 | Pixel pan p50 | Ordinary p95 | Pixel pan p95 |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Off | 1.95 | 0.40 | 2.10 | 0.45 |
| 1.5 | Off | 2.75 | 0.40 | 3.00 | 0.50 |
| 2 | Off | 3.55 | 0.55 | 3.90 | 0.65 |
| 2 | On | 4.05 | 1.30 | 4.45 | 1.55 |

Each sample starts at synthetic pointer dispatch and ends after the session publishes the presented frame. The replay drives the controller's scheduled callback after submission within the same animation frame. It includes Wasm rendering, buffer transfer and the 2D canvas upload call. It excludes waiting for the next refresh, compositor work, the final exact draw and feature query calls. Picking enables index construction. The first moving frame establishes the grid. Each enabled trial reused the next 62 frames, compared with zero shifts in ordinary mode. All 32 settled canvas images matched fresh draws byte for byte. The Wasm export added 199 bytes before compression and 39 bytes with Node gzip level 9.

### Reproduction

Build the Wasm package, serve the repository root with TypeScript modules transpiled to JavaScript and open a blank page on that origin. Run the following in the browser console with the tab in the foreground. The page needs space for a 496 × 384 canvas.

```js
const { replay } = await import('/docs/measurements/map-session/pixel-pan.mjs');
const wasm = await WebAssembly.compileStreaming(fetch('/packages/ml2drender/wasm/ml2drender_wasm.wasm'));
for (let run = 0; run < 2; run++) {
  for (const [ratio, picking] of [[2, false], [1.5, false], [1, false], [2, true]]) {
    for (const enabled of [false, true, true, false]) {
      console.log(await replay(wasm, ratio, enabled, picking));
    }
  }
}
```

Run `node packages/ml2drender/tests/pixel-pan.ts` for retained versus fresh renders on the same grid, including fractional pixel ratios, picking, projection and the exact final camera. Run `node packages/ml2drender/tests/browser.ts` for drag, cancellation, lost capture, pinch and inertia handoff.

## Labeled MapSession pans

The point replay above can scroll the entire image even when picking is enabled. Berlin Bright has symbol layers above the vector map. The renderer places and draws the symbols on every move. At `72b7164` the renderer scrolled a separate background only when queries were off. The [follow-up replay](#pixel-pans-with-labels-and-picking) tests reusing that background with queries on. A missing canvas shift hint therefore does not tell us whether the renderer reused the background internally.

The table gives median milliseconds from submission through synchronous presentation with an empty draw callback. It excludes the browser, GPU compositing, query calls and settlement. The last column measures the extra render without a pan hint when the drag ends. All 36 settled images matched the ordinary path byte for byte.

| Berlin Bright | DPR | Queries | Ordinary | Pixel pan | Final exact render |
| --- | ---: | --- | ---: | ---: | ---: |
| All layers | 1 | Off | 1.61 | 0.65 | 1.44 |
| All layers | 2 | Off | 3.52 | 1.18 | 3.44 |
| All layers | 1 | On | 1.96 | 2.01 | 1.81 |
| All layers | 2 | On | 3.98 | 4.07 | 3.72 |
| No symbols | 1 | Off | 1.20 | 0.27 | 1.08 |
| No symbols | 2 | Off | 2.74 | 0.44 | 2.66 |

To reproduce the timing run at `72b7164`, use Node 26.13 on macOS arm64 with the SIMD Wasm build and the Berlin fixtures from [pan-symbols.ts](pan-symbols.ts). Use the same local tile URLs, Noto Sans Regular glyph fallback and 1× sprite fallback as that replay. For the controls, remove all symbol layers. Use two `createMapSession` instances per row with `immutable` and `reusePixelBuffer` enabled, `progressive` off, `symbolFadeDuration: 0` and `queryable` as listed.

Start at the [Berlin center](../../examples/browser/replay/trajectory.ts) at z15.25 with a 496 × 384 CSS pixel viewport. Render the starting view once per pass. For each of the 63 moves in the [canvas replay](map-session/pixel-pan.mjs), derive the view with `transformMercatorView` from the starting view and the cumulative CSS displacement. Interleave the two sessions at each step, reversing their order on alternate passes. Advance each session clock by 16 ms per draw and supply `{ panOrigin: startView }` only for the moving frames of the pixel pan session. Render both again without a hint or submission and compare RGBA. Discard one warm-up pass and pool six passes (378 moves per mode and row).

A separate Node CPU profile of the hinted DPR 2 runs used a Wasm build with function names (`CARGO_PROFILE_WASM_STRIP=false cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm`). Sample at 200 µs over 15 passes after warm-up, including the initial and final draws. With queries off, 29% of samples were in `draw_sdf_glyph_rot` and 7% included symbol placement. With queries on, 55% included `draw_fill`. These are sampling estimates for this scene. The two query modes use different rendering paths.

## Pixel pans with labels and picking

This comparison keeps the pixel pan hint on in both builds. The timing baseline at `9660235` redraws the entire queryable map at the exact requested center. During a direct pan, the candidate snaps the displayed center by up to half an output pixel per axis. The candidate scrolls one premultiplied image below the symbols, paints the exposed strips and rebuilds the vector picking index across the whole viewport in style order. Symbol placement, fades and symbol hits still use the whole view. An index handed to an earlier frame stays independent. The optimization requires a valid direct pan and eligible vector layers below all symbols. At the time, interactive edits disabled this background cache for the rest of the session. See [Pixel pans after hover](#pixel-pans-after-hover) for the revised policy.

The Berlin Bright replay above ran on Node 26.13, macOS arm64, with the same 496 × 384 CSS viewport at z15.25. The table gives the median of three processes for each statistic, in milliseconds. Each process interleaves both builds and reverses their order on alternate passes. It times 378 moves per build after warm-up, from submission through presentation with an empty draw callback. Times exclude query calls, settlement, canvas upload and browser compositing.

| DPR | Picking | Wall p50, before → after | Wall p95, before → after | Thread CPU p50, before → after | Wasm MiB, before → after |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | On | 1.615 → 0.814 | 1.880 → 1.038 | 1.617 → 0.817 | 8.75 → 10.44 |
| 2 | On | 3.211 → 1.258 | 3.540 → 1.522 | 3.213 → 1.259 | 12.19 → 16.56 |
| 1 | Off | 0.459 → 0.458 | 0.588 → 0.571 | 0.461 → 0.460 | 7.44 → 7.44 |
| 2 | Off | 0.839 → 0.842 | 1.038 → 1.023 | 0.840 → 0.844 | 14.69 → 14.69 |

With picking enabled, median wall time fell in all three processes. Wasm memory is linear-memory capacity at the end of each run. The extra RGBA image itself holds 0.73 MiB at DPR 1 and 2.91 MiB at DPR 2, subject to a 16 MiB cap at the time (now 64 MiB, see [Larger images](#larger-images)). The SIMD module grew by 529 bytes, or 305 bytes with gzip level 9.

For a full redraw at the same displayed center, the correctness run uses `3e93721`, which honors the pan hint while redrawing the queryable background. It compared 800 frame pairs across zooms 15, 15.25, 16 and 17.33, DPR 1, 1.25, 1.5 and 2, and fade durations 0 and 180 ms. It included direction reversals, crossing both viewport edges with a tile intersection and settling on the exact camera. RGBA, loading and redraw flags matched. All 3,200 ordered feature comparisons matched across viewport, point and two box queries. A second check against the timing baseline compared the initial and settled frames of all 32 paths. Both builds agreed on these exact views.

Build each revision in its own checkout with a separate target directory and pass both modules to [pan-picking.mjs](map-session/pan-picking.mjs). Use the Berlin assets and fallbacks from [pan-symbols.ts](pan-symbols.ts). Run the checks and timings in separate processes.

```sh
cargo rustc --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm -- -C link-arg=--compress-relocations
# Run from the candidate checkout with FULL_WASM from 3e93721 and BASE_WASM from 9660235.
candidate=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
node docs/measurements/map-session/pan-picking.mjs "$FULL_WASM" "$candidate" fixtures/render/assets check
for mode in settled time time time; do
  node docs/measurements/map-session/pan-picking.mjs "$BASE_WASM" "$candidate" fixtures/render/assets "$mode"
done
```

## Larger images

Retained frames and pan backgrounds were limited to 4,194,304 output pixels (16 MiB), which excluded a 1440 × 800 CSS pixel map at a pixel ratio of 2. On 2026-12-29, the limit was raised to 16,777,216 output pixels (64 MiB), enough for 2560 × 1440 at the same ratio.

The table gives the median milliseconds from submission through an empty presentation callback at a pixel ratio of 2, and the linear memory of the Wasm instance after the run. The map is the `bangkok` real-world fixture at z12 with its symbol layers moved above the others. Each row is one Node 26.13 process per build on macOS arm64, with 30 measured frames after four warm-up frames. Other programs were running, so treat differences under about 20% as noise.

| CSS pixels | Change | 16 MiB limit | 64 MiB limit | Memory (MiB) |
| --- | --- | ---: | ---: | ---: |
| 1440 × 800 | Pan | 28.2 | 7.6 | 41.4 → 59.0 |
| 1440 × 800 | Pan, picking on | 27.8 | 10.0 | 50.3 → 81.1 |
| 1440 × 800 | Pan, no symbols | 19.7 | 2.3 | 41.4 → 41.4 |
| 1440 × 800 | Recolor one fill layer | 27.3 | 1.4 | 41.4 → 41.4 |
| 1920 × 1080 | Pan, picking on | 46.6 | 16.0 | 73.1 → 104.8 |
| 1920 × 1080 | Pan, no symbols | 33.5 | 3.3 | 73.1 → 73.1 |
| 1920 × 1080 | Recolor one fill layer | 40.8 | 2.2 | 73.1 → 73.1 |

Only pans below symbols use more memory, for the copy of the background. Wasm memory does not shrink afterwards. Sixteen separate `MapRenderer.renderView` calls at 1440 × 800 used the same memory with either limit and returned the same pixels, with `ttlMs` at both 0 and `Infinity`. The [stationary fade](stationary-fades.md) cache keeps its own 16 MiB limit.

## Frame reuse and invalidation

This comparison uses `d6e782e` and `c95ba66` on Apple silicon with Node 26.13.0. The candidate moves the choice of starting pixels into `FramePlan` and the four pixel caches into `KeptPixels`. A new stationary fade snapshot now allocates a small descriptor on the heap. Subsequent frames borrow the snapshot. Both builds use the same retention budgets.

The [Berlin replay](map-session/pan-picking.mjs) compares 800 pairs of Bright v9 frames across four zooms, four pixel ratios and two fade durations. All pixels, loading flags, redraw flags and 3,200 ordered picking results matched. The [presentation replay](map-session/frame-updates.mjs) adds 256 pairs of GeoJSON frames with hover edits and direction changes. It compares the image and hits as well as the physical shift, dirty rectangles and link to the previous output. Each pixel ratio exercised 14 shifts and 41 stationary updates with dirty rectangles.

Moving frame times below are medians of three process medians at z15.25. Each process alternates the order by pass, skips the warm-up pass and times 378 frames per build and setting. Memory is the Wasm linear memory capacity at the end of a run. It includes space the allocator can reuse.

| DPR | Picking | Wall p50 (ms) | Thread CPU p50 (ms) | Wasm memory (MiB) |
| --- | --- | ---: | ---: | ---: |
| 1 | On | 0.975 → 0.977 | 0.977 → 0.981 | 10.375 → 10.375 |
| 1 | Off | 0.557 → 0.558 | 0.559 → 0.559 | 7.4375 → 7.4375 |
| 2 | On | 1.566 → 1.570 | 1.570 → 1.573 | 16.5625 → 16.5625 |
| 2 | Off | 1.053 → 1.055 | 1.054 → 1.057 | 14.6875 → 14.6875 |

The wall medians differed by less than 0.3% in all four settings. The maximum Wasm memory across the 32 correctness runs was 16.6875 MiB in both builds. Capacity matched in 30 runs. With 180 ms fades at z15.25, it rose by 64 KiB at 1× and fell by 128 KiB at 1.25×. The module went from 5,018,845 to 5,016,582 bytes, or 1,856,590 to 1,855,668 bytes with gzip at level 9. Both revisions precede the source query changes in #550.

All 3,048 static fixture comparisons matched, including 1,360 standard, 800 hillshade and 888 raster cases.

Build the two modules with the Cargo command above, then run the following from the candidate checkout. Use the Berlin assets and glyph fallbacks described above for `REPLAY_ASSETS`. The static comparison uses the GL JS render fixtures pinned by `scripts/fetch-fixtures.sh`.

```sh
node scripts/compare-wasm.ts "$BASE_WASM" "$CANDIDATE_WASM" --fixtures fixtures/render
node docs/measurements/map-session/frame-updates.mjs "$BASE_WASM" "$CANDIDATE_WASM"
for mode in check time time time; do
  node docs/measurements/map-session/pan-picking.mjs "$BASE_WASM" "$CANDIDATE_WASM" "$REPLAY_ASSETS" "$mode"
done
```

## Shared layer drawing

This comparison uses `00657fa` and `c76249a` on macOS arm64 with Node 26.13.0. Both builds include the 64 MiB retention limit. The candidate shares per-layer drawing between full frames and repaints. It also aligns picking snapshots with the current style order after structural edits.

A targeted regression test moves a circle layer below a translucent background, recolors it, removes another layer and recolors it again. The test compares each partial redraw and its ordered viewport hits against a forced full draw. Before the fix the move alone left the pixels unchanged relative to a full draw but lost two polygon hits (71 hits instead of 73) and changed the order. The test now checks both edits.

The standard replay above matched across 3,048 static fixtures, 800 Berlin frames with 3,200 ordered picks, and 256 GeoJSON updates including shifts, dirty rectangles and links between frames. All 32 Berlin configurations matched in Wasm memory capacity, with a maximum of 16.6875 MiB. The Wasm module changed from 5,051,123 to 5,044,648 bytes, or 1,868,333 to 1,865,886 with gzip at level 9.

The Berlin benchmark runs the same trajectory with a pixel pan origin (`time`) and without it (`time-full`). Without snapping, each fractional move requires a full draw. Compare builds within each mode because snapping changes the displayed camera. Each process times 378 moves per build and setting with the same warm-up and alternating pass order as above. For each process, compute the percentage change in the median time relative to the baseline. The table reports the median of those changes across six processes, with the module order reversed for the last three. The range shows the smallest and largest wall-time changes. Positive changes indicate slower draws.

| Mode | DPR | Picking | Wall change | Wall range | Thread CPU change |
| --- | ---: | --- | ---: | ---: | ---: |
| Pixel pan | 1 | On | −0.05% | −0.47% to +1.25% | +0.05% |
| Pixel pan | 1 | Off | −0.32% | −2.05% to +0.73% | −0.23% |
| Pixel pan | 2 | On | 0.00% | −1.46% to +0.99% | +0.11% |
| Pixel pan | 2 | Off | −0.89% | −2.74% to +0.35% | −1.25% |
| Full | 1 | On | +0.62% | −0.70% to +3.52% | +0.31% |
| Full | 1 | Off | +0.40% | −1.75% to +1.68% | +0.37% |
| Full | 2 | On | −0.23% | −1.08% to +4.25% | −0.33% |
| Full | 2 | Off | +0.14% | −0.40% to +0.40% | +0.11% |

Median wall-time changes stayed below 1% in magnitude for all eight settings. The 1× full redraw with picking ranged from −0.70% to +3.52%, with all three reversed-order runs slower. The direction of the change varied across runs in every setting, so the measurements do not establish a consistent speedup.

Use the build and correctness commands in [Frame reuse and invalidation](#frame-reuse-and-invalidation) with these revisions, then run both timing modes.

```sh
cargo test --locked -p ml2drender --lib repaint_after_reordering_matches_full_draw_and_picking
for run in 1 2 3 4 5 6; do
  if [ "$run" -le 3 ]; then
    set -- "$BASE_WASM" "$CANDIDATE_WASM"
  else
    set -- "$CANDIDATE_WASM" "$BASE_WASM"
  fi
  for mode in time time-full; do
    node docs/measurements/map-session/pan-picking.mjs "$1" "$2" "$REPLAY_ASSETS" "$mode"
  done
done
```

## Pixel pans after hover

At `2962117`, one feature-state edit on a labeled map disabled background reuse for every subsequent drag, even after the state was cleared. An explicit pixel pan now seeds a new background on the first eligible move after an edit. Later moves shift that background. Neither operation saves a complete frame for edits. Ending the gesture restores the exact camera and lets a settled frame support partial redraws again. Ordinary camera updates keep the previous rules.

The [Berlin replay](map-session/pan-picking.mjs) sets hover on one transportation feature ID at 16 ms and clears it on the next submission. Bright v9 does not read this state, so the comparison isolates the effect of edit history. The Rust test `pixel_pans_across_feature_edits_match_full_redraws` separately changes a circle's color during and after a gesture. It checks the selected draw path, retained buffers, RGBA, animation flags and picking against forced redraws at the same displayed camera.

For the 496 × 384 CSS pixel viewport at z15.25 on Node 26.13 (macOS arm64), each process alternated build order by pass and timed 378 moves per build and setting after warm-up. Timing includes submission, rendering and presentation with an empty callback. It excludes the hover change itself, the final exact draw, query calls, network and browser compositing. The table shows medians over six paired processes per history, three starting in each module order. The change column uses the median of paired wall-time ratios. The first two trials overlapped other builds and were excluded.

| History | DPR | Picking | Wall p50 (ms) | Change | Thread CPU p50 (ms) | Wasm capacity (MiB) |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Hover | 1 | On | 2.540 → 1.329 | -47.8% | 2.530 → 1.333 | 8.938 → 9.875 |
| Hover | 1 | Off | 1.883 → 0.740 | -61.4% | 1.883 → 0.743 | 5.938 → 7.438 |
| Hover | 2 | On | 5.230 → 2.045 | -60.8% | 5.091 → 2.031 | 12.188 → 17.312 |
| Hover | 2 | Off | 4.597 → 1.466 | -67.9% | 4.423 → 1.457 | 8.812 → 14.688 |
| None | 1 | On | 1.248 → 1.243 | -0.9% | 1.243 → 1.231 | 10.438 → 10.438 |
| None | 1 | Off | 0.704 → 0.707 | -0.6% | 0.706 → 0.703 | 7.438 → 7.438 |
| None | 2 | On | 1.906 → 1.907 | -0.04% | 1.909 → 1.897 | 16.562 → 16.562 |
| None | 2 | Off | 1.308 → 1.308 | -0.2% | 1.310 → 1.311 | 14.688 → 14.688 |

All six pairs were faster after hover in each setting. Wall time varied more than thread CPU time, so these medians do not establish a browser frame rate. Wasm capacity includes reusable allocator space. Across the 32 hover correctness runs the maximum increased from 12.3125 to 18.1875 MiB. The module changed by −12 bytes raw and +44 bytes with gzip at level 9.

Without hover, 800 frame pairs and 3,200 ordered query comparisons matched across builds. Comparing the new build with and without hover also matched all 800 frames and 3,200 query results. The baseline failed that history check at z15, DPR 1 on the second move. After an edit the baseline had used exact centers during motion, while the new build honors the gesture's half-output-pixel snapping allowance. Across builds with hover we compared only the initial and settled frames. All 64 pairs matched. The four GeoJSON update replays (256 pairs) and 3,048 static fixtures also matched.

Use the Wasm build and replay assets from [the picking experiment](#pixel-pans-with-labels-and-picking). Set `BASE_WASM` to the build from `2962117` and run from the candidate checkout.

```sh
replay=docs/measurements/map-session/pan-picking.mjs
node "$replay" "$BASE_WASM" "$CANDIDATE_WASM" "$REPLAY_ASSETS" check
node "$replay" "$CANDIDATE_WASM" "$CANDIDATE_WASM" "$REPLAY_ASSETS" check candidate-hover
node "$replay" "$BASE_WASM" "$CANDIDATE_WASM" "$REPLAY_ASSETS" settled hover
for run in 1 2 3; do
  for edits in none hover; do
    node "$replay" "$BASE_WASM" "$CANDIDATE_WASM" "$REPLAY_ASSETS" time "$edits"
    node "$replay" "$CANDIDATE_WASM" "$BASE_WASM" "$REPLAY_ASSETS" time "$edits"
  done
done
```
