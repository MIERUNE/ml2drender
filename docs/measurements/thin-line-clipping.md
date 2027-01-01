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

## Four-pixel endpoint masks

Base `6f61574`, macOS arm64, Rust 1.100.1, Node 24.22.1, SIMD Wasm. A thin line crosses few pixels on most rows. In the first Orthographic view below, 736,517 rows reached endpoint clipping with a mean width of 3.19 pixels. Only 364,432 rows survived. Ordinary Web Mercator had 304,253 incoming rows with a mean width of 3.67 pixels and 160,802 surviving rows.

To isolate the cost on the base revision, use the line-only replay below and instrument `rasterize_segment` to skip the rest of each row before endpoint clipping, before tile clipping, or before shading. Rotate those variants with the unmodified path and variants that omit the row loop, segment rasterization or all of `draw_segments`. Take the median of 13 sweeps after four warmups. Skipping before endpoint clipping versus before tile clipping gave 15.68 versus 28.70 ms on Orthographic and 4.79 versus 10.62 ms on Web Mercator. The corresponding cost of shading was about 9.7 and 4.6 ms. These differences include instrumentation and changes in control flow.

For an incoming span of one to four pixels, test four centers per endpoint and intersect both masks with the width mask. Each half-plane keeps a contiguous interval, so the lowest and highest set bits identify the exact run to shade. Adjacent segments use complementary tests for a shared bisector, including ties. Wider rows retain the binary search. An explicit Wasm SIMD prototype performed similarly to the portable Rust version.

### Replay

Use the build and 21 cached MapLibre demo tiles from the [moving-center replay](projected-views.md#replay-of-a-moving-projection-center). Run the following from the candidate checkout. Each command uses a fresh process and alternates the order of the two modules. The line-only mode pans between the same two views for 25 timed pairs after six warmups. Other modes use nine timed pairs after two warmups and include the background and fills. All world views are 1400 × 800 without symbols.

```sh
for camera in Orthographic web; do
  node scripts/bench-projected-drag.ts before.wasm after.wasm tiles lines "$camera"
  node scripts/bench-projected-drag.ts before.wasm after.wasm tiles pan "$camera"
done
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles drag Orthographic
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles limb Orthographic
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles pan 54032
node scripts/bench-projected-drag.ts before.wasm after.wasm tiles drag 54032
cargo test --locked -p ml2drender --lib line_segment
```

Times are first-run medians in milliseconds. Each percentage is the median of the per-pair changes in one process.

| Camera and motion | Base | Masks | Paired changes |
| --- | ---: | ---: | --- |
| Orthographic, lines only | 41.3 | 39.5 | −4.14%, −4.99%, −4.88% |
| Web Mercator, lines only | 14.4 | 13.5 | −6.10%, −5.39%, −6.24% |
| Orthographic, pan | 66.2 | 64.0 | −3.19%, −3.06%, −3.38% |
| Orthographic, moving center | 100.7 | 98.2 | −2.53%, −1.85%, −2.97% |
| Orthographic, rotated horizon | 111.0 | 109.1 | −1.84%, −1.80% |
| Web Mercator, pan | 16.0 | 15.0 | −6.01%, −6.39% |
| Azimuthal Equidistant, pan | 80.8 | 79.9 | −0.66%, −1.08% |
| Azimuthal Equidistant, moving center | 132.5 | 130.8 | −0.84%, −0.44% |

The [Berlin replay](projected-views.md) at 1024 px with one view, both tile policies and five cameras ranged from −0.9% to +1.1% in two runs of 21 pairs after six warmups. Web Mercator with retained tiles was 1.0% and 1.1% slower. Repeating just that case with 151 measured pairs gave +0.4% and +0.2% in the original order. With the modules swapped the base was 1.1% and 0.2% faster. Comparing the base with itself gave −0.9%. A small urban regression remains possible.

All 340 world-view pairs, 540 Berlin pairs and 628 longer Berlin comparison pairs matched byte for byte, including warmups. Final Wasm linear memory capacity was unchanged in each comparison. The module grew by 499 bytes with `gzip -9n` (1,787,937 to 1,788,436 bytes). Native speed was not measured.

## Bounded search from the outside of a row

On Tokyo streets, most rows already lie inside both endpoint cuts. The dot
product changes monotonically along each row. Start on the side most likely
to be cut off and stop at the first pixel that belongs to the stroke. After
eight rejected centers, binary search the remaining interval. A long row
keeps a logarithmic worst case. Short and long rows now use the same test
for a pixel exactly on a join.

Replaying the segment endpoints, directions and clip rectangles captured on
eight Tokyo tiles gives the following counts. Each linear endpoint can
contribute one test of a row. A round cap has no linear cut. If the first
endpoint rejects the whole row, the second is skipped.

| DPR | Endpoint clips | First pixel accepted | Search after 4 misses | Search after 8 misses |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1,003,505 | 804,025 | 16,388 | 160 |
| 2 | 1,521,163 | 1,233,473 | 62,375 | 5,323 |

### Static rendering

OpenFreeMap Bright with OpenStreetMap snapshot `20261227_080001_pt`, z14,
512 CSS pixels. The eight x/y pairs are 14552/6451, 14553/6450, 14549/6451,
14549/6452, 14553/6454, 14554/6449, 14552/6450 and 14553/6451.
Use a fresh renderer with bucket retention disabled and in-memory resources.
Time through RGBA, excluding encoding. The lines-only case keeps the background and line
layers. The full map includes labels.

Each batch rotates tile order and alternates ABBA and BAAB across tiles.
Average the two samples per version across the eight tiles, then take the
median of the paired percentage changes. A negative value means less time.
The counts show faster batches. For Wasm, reverse module load order and
DPR order in the second process. Native uses both variants in one binary.
Some runs overlapped builds. The full map is the primary comparison.
In the package comparison, the second process showed smaller savings
(0.67% and 0.82% for DPR 1 and 2) than the first (2.35% and 2.56%).

| Baseline | Backend | Layers | DPR 1 | DPR 2 |
| --- | --- | --- | ---: | ---: |
| `dbbde814` | Wasm package | Full map | -2.29% (15/21) | -2.01% (17/21) |
| `34dd0bc8` | Wasm | Full map | -1.92% (18/21) | -1.69% (18/21) |
| `34dd0bc8` | Wasm | Lines | -2.28% (18/21) | -0.87% (17/21) |
| `34dd0bc8` | Native | Full map | -2.56% (11/15) | -2.76% (15/15) |
| `34dd0bc8` | Native | Lines | -6.71% (13/15) | -6.20% (13/15) |

The package build compares against `dbbde814` with the Wasm linker flag
`--compress-relocations`. The Wasm module grew by 3,144 bytes, or 149 bytes
with gzip at level 9. The second comparison includes [#639](https://github.com/MIERUNE/ml2drender/pull/639)
on both sides at `34dd0bc8`, using the Cargo `wasm` and `native` profiles.
The only source change between A and B in each pair is in `line_segment.rs`.
Wasm measures Node 26.13.0 thread CPU time and native measures elapsed time
on macOS arm64 with Rust 1.100.1. [Paired timings](thin-line-endpoints.csv)
give milliseconds per image. The extra Wasm cases cover DPR 3 and two
square views centered at the 14553/6451 tile corner at DPR 1, z14 for
2048 and z15 for 4096. Each large view has only five measured batches.

Every Tokyo case matched its baseline byte for byte during warmup. The
world line replays above with Web Mercator and Orthographic also matched
in all 62 comparisons. On `dbbde814` and the candidate, the native GL JS
fixture reports were identical across all 1,489 rendered image hashes,
including 11 projected views. Both had 25 failures against the upstream
references. All 1,489 repeat renders matched in each build.

## Solving for the crossing

[#743](https://github.com/MIERUNE/ml2drender/pull/743) replaced the search from the outside of a row with two inline tests and an outlined search. Over many distinct tiles that made static tiles slower. The clip now tests both ends of the row, which settles the rows kept or dropped whole. For the rest it solves for the crossing with one division and steps to the pixel where the test changes. The same pixel test still decides every boundary, so adjacent segments stay complementary.

The table compares this with main at `f33842a2` on OpenFreeMap Liberty without its building extrusions: 60 distinct z14 tiles, 15 per city, 512 CSS pixels at DPR 2, buckets built on the first round and reused afterwards. Builds alternate on each tile, and each tile counts its fastest of six rounds. Times are Node main-thread CPU time through RGBA on macOS arm64 with SIMD Wasm. The machine was running other work.

| Tiles | Change |
| --- | ---: |
| Tokyo | -1.5% |
| Berlin | -0.4% |
| Cairo | -3.6% |
| Seoul | -2.6% |
| All (7.32 to 7.17 ms per tile) | -2.1% |

All 60 images are identical, as are the hashes of the native render tests and every image compared by `scripts/compare-wasm.ts`.
