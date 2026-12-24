---
type: Measurement
title: "Translucent fill scans and polygon bounds"
status: stable
---

# Translucent fill scans and polygon bounds

## Direct blending with coverage counts

The scan reports how many triangles cover each run. Since the triangles all have the same winding after normalization, their directed edges add one unit of winding per covering triangle. Opposite crossings at the same pixel cancel before the renderer emits a run. Each triangle of a solid fill supplies the same color, so repeating the blend once per covering triangle preserves RGBA8 rounding. The renderer still draws polygons in order and checks masks and opaque depth.

This replaces the temporary array of up to 4,096 spans in 9764b2f. Overlap and span count no longer trigger a second pass through the triangles. Patterned and projected fills, lone triangles and numerically sensitive cases retain the original triangle path. Both revisions keep the conservative 16-byte tile-space bounds per polygon.

Compare three SIMD WASM builds on macOS arm64 with Node 26.13.0 and Rust 1.100. Use separate target directories for 800095d (base), 9764b2f (buffered) and the current change (direct). For the Berlin sweep below, use zero bearing and no fade, time each awaited renderView with `process.threadCpuUsage()`, and rotate the three builds after every frame. Change the starting order for each of three runs. Check RGBA at every frame, including warmup. Report the median paired percentage change in mean frame CPU time and the final WASM linear memory in 64 KiB pages. Small timing differences are inconclusive.

The building controls keep the Bright background and `building` layer. The opaque control uses z14.5–14.95. The translucent case uses z14.5–16.5 and sets fill-color to #9386a2, fill-opacity to 0.45 and fill-antialias to false. Both full styles use z14.5–16.5.

| View | Direct vs base | Direct vs buffered | Pages (base / buffered / direct) |
|---|---:|---:|---:|
| Bright | −6.3% | +1.9% | 270 / 291 / 291 |
| Basic | −1.2% | +0.5% | 206 / 208 / 208 |
| Opaque buildings | −1.7% | +1.0% | 133 / 134 / 134 |
| Translucent buildings | −41.4% | +12.6% | 158 / 164 / 164 |

All 3,600 frames matched across the three builds. Direct blending eliminates the span array and the overlap fallback but was slower than buffering in the translucent building stress case in all three runs. Moving the source color cache check outside the pixel loop did not consistently recover this difference, so the implementation uses the existing blend function. The local runs overlapped with other jobs.

For the full benchmark, run `node scripts/bench.ts base=../base before=../buffered after=. --paired --samples 15 --thread-cpu` after building all three checkouts. Peak memory was 34.6 MiB for each. Over 340 XYZ tiles, the direct version changed CPU time by −0.6% for Bright and +0.8% for Basic versus base. All 31 image comparisons matched. The gzip -9nc sizes were 1,311,998, 1,313,514 and 1,313,144 bytes respectively. The direct version saves 370 bytes versus buffered.

The direct version matched the base native results.json with 30 known differences, 696 skips and all 1,181 reuse checks passing. The WASM comparison with the script from f838eaf matched all 2,979 images. The 6,000-case randomized test compares coverage counts per pixel. A separate test checks repeated blending with a masked area, occlusion and up to three overlapping triangles.

## Earlier buffered implementation (9764b2f)

Compared with 800095d on macOS arm64. This baseline includes the solid outline change from #127. Timings cover both new optimizations together.

| Continuous view | Pairs | Native | WASM SIMD |
|---|---:|---:|---:|
| Bright z14.5–16.5 | 5 | −10.36% | −7.22% |
| Basic z14.5–16.5 | 5 | −1.90% | −1.58% |
| Bright z14.5–16.5, bearing 0–40° | 2 | −6.15% | −4.84% |
| Bright z16.05–16.5 | 2 | −0.57% | +0.55% |

Small changes and the two-pair checks are inconclusive. Bright z14.5–16.5 improved in all five pairs on each platform. Median frame means changed from 3.88 to 3.47 ms native and 4.227 to 3.878 ms WASM.

### Reproduction

Use the [Berlin sweep](fill-polygon-scan.md#reproduction) with the Bright and Basic v9 fixtures. Build native with cargo --release and WASM with cargo build --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm. Use a 768 × 768 view at DPR 1, no margin, centered at the northwest corner of XYZ 14/8803/5375. For frame i set t = 1 − |2(i mod 240)/240 − 1|. Interpolate zoom and bearing linearly by t and add 0.0008t degrees longitude. Keep one renderer for 60 warmup and 240 measured frames. Native uses elapsed time including set_view, local resource provision and render_frame with fade time i × 16.67/180. WASM uses process.cpuUsage around renderView with infinite cache TTL. Alternate build order by pair and, on WASM, also by frame. Report the median of paired percentage changes in mean time. Hash all measured RGBA bytes outside the timer.

All paired hashes matched. Native render-tests with ML2D_VERIFY_REUSE=1 produced identical results.json (1,866 cases plus 11 projections, 30 existing failures and 696 skips). All 1,181 reuse checks matched. The WASM comparison with direct TypeScript imports matched 1,303 standard, 800 hillshade and 876 raster images. The local timing drivers are external.

The gzip -9nc module grew from 1,311,998 to 1,313,514 bytes. Each polygon stores four additional f32 coordinates. Buffered spans are capped at 4,096 triples of usize per draw (48 KiB on wasm32). At the limit or on overlap, the renderer draws the original triangles before any span has been blended. Peak memory and the full tile benchmark were not measured for this build.
