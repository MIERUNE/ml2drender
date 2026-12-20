# Globe raster sampling on a projected tile mesh

This experiment measures two 512 × 512 globe views from the GL JS render fixtures on
`39e899f`. The patch is for an isolated Wasm build only. It assumes zero bearing, no
margin, pixel ratio 1, a fully spherical view and 256 × 256 linearly filtered tiles
at source zoom 1. It hardcodes camera and grid parameters and exposes a test-only
mode switch. The normal renderer does not load it.

## What changed

- **0 — Baseline.** Use the existing direct tiled raster path.
- **1 — Mesh.** Split each tile into 64 × 64 quads, split the quads along the
  northeast–southwest diagonal and interpolate texture coordinates with perspective
  correction. Keep the original inverse projection for mip selection. Cache groups
  of up to four adjacent pixels with the same tile and mip level per Warp.
- **2 — Shared vertices.** Share trigonometry across rows and columns, retain two
  vertex rows and increment barycentric coordinates along each scanline.
- **3 — Mesh derivatives.** Also use the interpolated coordinates for neighboring
  pixel differences when selecting the mip level. This skips the repeated inverse
  projection of scanlines. Warp construction and initialization of the first row remain.
- **4 — Banded streaming and lazy compact cache.** Project the 131 × 129 shared
  vertices once and rasterize in 128-row `[f64; 2]` bands (130 × 512 × 16 B ≈ 1.01 MiB
  with 1-row overlap for mip derivatives), streaming 4-pixel SIMD runs directly on the
  first draw of a Warp without allocating a 4 MiB coordinate table or eager 3.15 MiB
  job cache. Only a repeated draw on the same Warp populates a compact 40-byte/job
  cache (`shrink_to_fit`), and the unused initial row inverse projection is skipped.

## Timings

Apple arm64, Node 26.13.0, Rust 1.100, Wasm SIMD. Each cell gives median calling-thread
CPU milliseconds for renderView. Percentages are medians of within-round changes
against mode 0. Three processes per workload, 16 rounds each, rotating the starting
mode after each round. Initial loading and four warmup rounds are excluded.
The moving camera advances 0.25° east per round. Fixed views redraw the same camera.

| Mode | Moving planet | Moving pole | Fixed planet | Fixed pole |
| --- | ---: | ---: | ---: | ---: |
| 0 | 7.37 | 21.28 | 3.43 | 10.12 |
| 1 | 9.53 (+29.0%) | 26.68 (+25.5%) | 0.51 (−85.4%) | 1.30 (−87.2%) |
| 2 | 7.98 (+8.5%) | 23.68 (+11.6%) | 0.49 (−85.6%) | 1.29 (−87.2%) |
| 3 | 6.17 (−16.7%) | 16.85 (−20.8%) | 0.50 (−85.7%) | 1.29 (−87.3%) |
| 4 | 6.30 (−14.6%) | 17.26 (−18.8%) | 0.49 (−85.6%) | 1.30 (−87.2%) |

Fixed views reuse cached sampling work. This experiment does not measure first
paint or applications that skip unchanged frames. During movement, mode 3 still
builds a 4 MiB coordinate table and stores sampling groups. At the end of the moving
runs, Wasm linear memory grew from 101 to 244 pages for planet and 71 to 181 for
pole (+8.94 and +6.88 MiB). Mode 4 cuts the moving-camera memory growth by 76% and
73% — to 136 pages (+2.19 MiB) for planet and 101 pages (+1.88 MiB) for pole — while
preserving fixed-camera redraw speed (−85.6% / −87.2%) and matching mode 3 byte for
byte. (With `BAND = 32`, moving memory drops further to 115 / 89 pages, or +0.88 /
+1.13 MiB, at −13.9% / −15.5% moving CPU time.) Page counts measure allocated capacity.

## Reference comparisons

Use the baseline's closest GL JS fixture for all modes, expected-flaky.png for
raster-planet and expected.png for raster-pole. Each cell gives pixelmatch differences
at threshold 0.1285 and the sum of absolute premultiplied RGBA channel errors.
RGB is multiplied by alpha and rounded to the nearest byte before comparison.

| Mode | Planet | Pole |
| --- | ---: | ---: |
| 0 | 16 / 72,905 | 53 / 265,624 |
| 1 and 2 | 16 / 39,962 | 51 / 140,420 |
| 3 and 4 | 15 / 38,572 | 50 / 141,209 |

Mode 3 (and mode 4, which matches mode 3 byte for byte across fixed, moving and sweep
runs) resolved ten pole mismatches and introduced seven relative to mode 0.
Pole absolute error increased 0.56% relative to mode 1. In a separate 360° sweep
at 7.5° intervals, modes 1 and 2 matched byte for byte. Modes 0 and 3 agreed on
alpha, and every mode reproduced its starting frame. Individual color channels
differed by up to 117/255 between modes 1 and 3. The sweep has no GL JS reference.
Temporal stability, other zooms, tile seams and memory use at higher resolutions
need investigation before considering production use.

## Reproduction

Use a checkout with the render fixtures available under fixtures/render.
The scripts need Node 26, Rust 1.100 with wasm32-unknown-unknown, Python 3,
NumPy and Pillow. Run from the repository root in a POSIX shell. Output files
are written in a new temporary directory.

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

Timing CSV columns are scene, round, mode and CPU microseconds. The sweep CSV
records scene, longitude, alpha changes between modes 0 and 3, changed bytes
between modes 1 and 3, and maximum absolute byte difference between modes 1 and 3.
