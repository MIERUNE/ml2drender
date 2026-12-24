---
type: Measurement
title: "Clipping thin line segments"
status: stable
---

# Clipping thin line segments

At each cap or join, the thin-line rasterizer partitions a scanline by the sign of a dot product. Previously it computed the crossing, rounded it to an integer, then corrected that estimate with the pixel-center test. It also stored a reciprocal per endpoint.

The dot product is monotone along a row. Testing the end with the lowest value accepts the entire span when that pixel is inside. Otherwise a binary search locates the boundary. Both steps use the same test, including the rule for a pixel exactly on a join. This keeps adjacent translucent segments from painting that pixel twice.

## Measurements

Base `2b1b1e3`, macOS arm64, Rust 1.100.1, Node 26.13.0, SIMD Wasm. A sampling profile of Bright attributed about 8% of the samples during pan, zoom and rotation to `PathPainter::draw_segments`, including inlined rasterization. In a separate run restricted to line layers it accounted for 29–37%. Profiling used a build with function names retained.

The production module shrank by 12,816 bytes (4,572,267 to 4,559,451), or 2,809 bytes with `gzip -n -4` (1,688,350 to 1,685,541).

The table shows the median saving in main-thread `renderView` CPU time. Positive values mean faster. Take the median within each process and then the median over three processes. Each A/A column is one process with the base module on both sides. The first runs overlapped local builds.

| Scenario | Lines only | A/A (lines) | Full map | A/A (full) |
| --- | ---: | ---: | ---: | ---: |
| Bright still | 1.98% | 0.00% | −0.67% | 0.73% |
| Bright pan | 2.43% | 1.10% | 1.77% | 0.09% |
| Bright zoom | 1.36% | 0.84% | −1.01% | −0.52% |
| Bright rotate | 0.72% | 0.36% | 1.22% | 0.71% |
| Bright fresh | −0.50% | −4.55% | −0.65% | 1.50% |
| Bright switch | 0.26% | −1.88% | −0.71% | −3.99% |
| Bright revisit | −0.09% | −2.02% | −0.39% | 3.11% |
| Basic pan | 1.38% | 0.00% | −0.26% | −2.12% |

All 2,880 full frames and 2,880 line-only frames matched the base RGBA bytes. The clearest gain was in the isolated Bright pan, with 2.43%, 2.11% and 2.72% savings across the three processes. Full-frame results varied across processes and overlapped the same-binary control range. The size reduction was independent of timing noise.

The six focused cases from [line drawing](line-drawing.md#reproduction) also passed with 60 pairs each. The peak Wasm memory across these cases was 18.4 MiB for both builds. No timing difference met the benchmark's consistency threshold for a speedup or slowdown.

With the pinned GL JS fixtures (`e99b5ba`), native output hashes matched for all 1,482 rendered cases, including 11 projected views. Both builds passed the second-render check and had the same 15 known failures.

## Reproduction

Follow the [paired frame benchmark](empty-line-buckets.md#reproduce) with the base and candidate in separate target directories. Pass `120` after `$scenarios` on all four invocations. For the isolated run, keep only line layers and their paint-only variants after reading the style in `frame-cost.mjs`, as in `scripts/bench.ts`.

```js
const lines = new Set(style.layers.filter(l => l.type === 'line').map(l => l.id));
style.layers = style.layers.filter(l => lines.has(l.ref ?? l.id));
```

For the native comparison, run the following in each checkout and compare `target/test-report/render/results.json` and `hyab.json`.

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
```

For profiles, build the base separately with `CARGO_PROFILE_WASM_STRIP=none`. Run the script in `profile` mode with `"$BASE" - pan,zoom,rotate,fresh 200` for the full style and `"$BASE" - pan,zoom,rotate 420` for lines only. Use the same Node flags as the paired benchmark. For the direct pixel-center and join tests, run `cargo test --locked -p ml2drender --lib line_segment`.
