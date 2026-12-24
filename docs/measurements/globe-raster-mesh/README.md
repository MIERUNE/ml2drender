---
type: Measurement
title: "Globe raster sampling on a projected tile mesh"
status: stable
---

# Globe raster sampling on a projected tile mesh

This experiment measures two 512 × 512 globe views from the GL JS render fixtures on `39e899f`. The patch is for an isolated Wasm build only. It assumes zero bearing, no margin, pixel ratio 1, a fully spherical view and 256 × 256 linearly filtered tiles at source zoom 1. It hardcodes camera and grid parameters and exposes a test-only mode switch. The normal renderer does not load it.

## What changed

- **0 — Baseline.** Use the existing direct tiled raster path.
- **1 — Mesh.** Split each tile into 64 × 64 quads, split the quads along the northeast–southwest diagonal and interpolate texture coordinates with perspective correction. Keep the original inverse projection for mip selection. Cache groups of up to four adjacent pixels with the same tile and mip level per Warp.
- **2 — Shared vertices.** Share trigonometry across rows and columns, retain two vertex rows and increment barycentric coordinates along each scanline.
- **3 — Mesh derivatives.** Also use the interpolated coordinates for neighboring pixel differences when selecting the mip level. This skips the repeated inverse projection of scanlines. Warp construction and initialization of the first row remain.
- **4 — Banded streaming, exact spans, exponent mip level and lazy compact cache.** Project the 131 × 129 shared vertices once into a compact 4-value layout (`[x, y, q, zq]`, 528 KiB), bin visible triangles into 16 horizontal 32-row bands in a single pass, and rasterize each band into a reusable 34 × 512 `[f64; 2]` buffer (278 KiB, 1-row overlap for mip derivatives) using exact 4-edge linear horizontal span clipping instead of bounding-box scanning. Compute the integer mip level directly from squared neighbor differences and IEEE 754 exponent bits (no per-pixel `f64::log2`), stream 4-pixel SIMD runs directly on the first draw of a Warp without allocating a 4 MiB table or eager 3.15 MiB job cache, populate a compact 40-byte/job cache (`shrink_to_fit`) only on a repeated draw of the same Warp, and skip the unused initial row inverse projection.

## Timings

Apple arm64, Node 26.13.0, Rust 1.100, Wasm SIMD. Each cell gives median calling-thread CPU milliseconds for renderView. Percentages are medians of within-round changes against mode 0. Three processes per workload, 16 rounds each, rotating the starting mode after each round. Initial loading and four warmup rounds are excluded. The moving camera advances 0.25° east per round. Fixed views redraw the same camera.

| Mode | Moving planet | Moving pole | Fixed planet | Fixed pole |
| --- | ---: | ---: | ---: | ---: |
| 0 | 7.29 | 20.94 | 3.43 | 10.14 |
| 1 | 9.46 (+29.7%) | 26.34 (+26.0%) | 0.51 (−85.1%) | 1.32 (−87.1%) |
| 2 | 7.90 (+8.4%) | 23.37 (+11.5%) | 0.50 (−85.3%) | 1.29 (−87.2%) |
| 3 | 6.08 (−16.6%) | 16.58 (−20.5%) | 0.52 (−84.9%) | 1.29 (−87.4%) |
| 4 | 5.81 (−20.4%) | 15.59 (−25.3%) | 0.49 (−85.6%) | 1.28 (−87.4%) |

Fixed views reuse cached sampling work. This experiment does not measure first paint or applications that skip unchanged frames. During movement, mode 3 still builds a 4 MiB coordinate table and stores sampling groups. At the end of the moving runs, Wasm linear memory grew from 101 to 244 pages for planet and 71 to 181 for pole (+8.94 and +6.88 MiB). Mode 4 cuts the moving-camera memory growth by 93% and 91% — to 111 pages (+0.63 MiB) for planet and 81 pages (+0.63 MiB) for pole — while outperforming mode 3 in both moving (−20.4% / −25.3%) and fixed (−85.6% / −87.4%) views and matching mode 3 byte for byte. Page counts measure allocated capacity.

## Reference comparisons

Use the baseline's closest GL JS fixture for all modes, expected-flaky.png for raster-planet and expected.png for raster-pole. Each cell gives pixelmatch differences at threshold 0.1285 and the sum of absolute premultiplied RGBA channel errors. RGB is multiplied by alpha and rounded to the nearest byte before comparison.

| Mode | Planet | Pole |
| --- | ---: | ---: |
| 0 | 16 / 72,905 | 53 / 265,624 |
| 1 and 2 | 16 / 39,962 | 51 / 140,420 |
| 3 and 4 | 15 / 38,572 | 50 / 141,209 |

Mode 3 (and mode 4, which matches mode 3 byte for byte across fixed, moving and sweep runs) resolved ten pole mismatches and introduced seven relative to mode 0. Pole absolute error increased 0.56% relative to mode 1. In a separate 360° sweep at 7.5° intervals, modes 1 and 2 matched byte for byte. Modes 0 and 3 agreed on alpha, and every mode reproduced its starting frame. Individual color channels differed by up to 117/255 between modes 1 and 3. The sweep has no GL JS reference. Temporal stability, other zooms, tile seams and memory use at higher resolutions need investigation before considering production use.

## Reproduction

Use a checkout with the render fixtures available under fixtures/render. The scripts need Node 26, Rust 1.100 with wasm32-unknown-unknown, Python 3, NumPy and Pillow. Run from the repository root in a POSIX shell. Output files are written in a new temporary directory.

```sh
set -eu
root=$(pwd)
note="$root/docs/measurements/globe-raster-mesh"
work=$(mktemp -d)
git archive 39e899f | tar -x -C "$work"
cd "$work"
git apply "$note/probe.patch"
cp "$note/pm.rs" "$note/replay.mjs" .
rustc +1.100 --edition=2024 -O pm.rs -o pm
cargo +1.100 build --locked --profile wasm --target wasm32-unknown-unknown -p ml2drender-wasm
sh "$note/measure.sh" "$root/fixtures/render"
```

Timing CSV columns are scene, round, mode and CPU microseconds. The sweep CSV records scene, longitude, alpha changes between modes 0 and 3, changed bytes between modes 1 and 3, and maximum absolute byte difference between modes 1 and 3.
