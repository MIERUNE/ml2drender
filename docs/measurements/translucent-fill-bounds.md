# Translucent fill scans and polygon bounds

Compared with 800095d on macOS arm64. This baseline includes the solid
outline change from #127. Timings cover both new optimizations together.

| Continuous view | Pairs | Native | WASM SIMD |
|---|---:|---:|---:|
| Bright z14.5–16.5 | 5 | −10.36% | −7.22% |
| Basic z14.5–16.5 | 5 | −1.90% | −1.58% |
| Bright z14.5–16.5, bearing 0–40° | 2 | −6.15% | −4.84% |
| Bright z16.05–16.5 | 2 | −0.57% | +0.55% |

Small changes and the two-pair checks are inconclusive. Bright z14.5–16.5
improved in all five pairs on each platform. Median frame means changed
from 3.88 to 3.47 ms native and 4.227 to 3.878 ms WASM.

## Reproduction

Use the [Berlin sweep](fill-polygon-scan.md#reproduction) with the Bright
and Basic v9 fixtures. Build native with cargo --release and WASM with
cargo build --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm.
Use a 768 × 768 view at DPR 1, no margin, centered at the northwest
corner of XYZ 14/8803/5375. For frame i set t = 1 − |2(i mod 240)/240 − 1|.
Interpolate zoom and bearing linearly by t and add 0.0008t degrees longitude.
Keep one renderer for 60 warmup and 240 measured frames. Native uses
elapsed time including set_view, local resource provision and render_frame
with fade time i × 16.67/180. WASM uses process.cpuUsage around renderView
with infinite cache TTL. Alternate build order by pair and, on WASM, also
by frame. Report the median of paired percentage changes in mean time.
Hash all measured RGBA bytes outside the timer.

All paired hashes matched. Native render-tests with ML2D_VERIFY_REUSE=1
produced identical results.json (1,866 cases plus 11 projections, 30
existing failures and 696 skips). All 1,181 reuse checks matched.
The WASM comparison with direct TypeScript imports matched 1,303 standard,
800 hillshade and 876 raster images. The local timing drivers are external.

The gzip -9nc module grew from 1,311,998 to 1,313,514 bytes. Each polygon
stores four additional f32 coordinates. Buffered spans are capped at 4,096
triples of usize per draw (48 KiB on wasm32). At the limit or on overlap,
the renderer draws the original triangles before any span has been blended.
Peak memory and the full tile benchmark were not measured for this build.
