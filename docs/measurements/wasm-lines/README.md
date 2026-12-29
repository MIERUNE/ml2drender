---
type: Measurement
title: "Wasm SIMD line profile on Americana"
status: stable
---

# Wasm SIMD line profile on Americana

On the December 20, 2026 renderer snapshot, **most spans were short.** Of 1,006,802 solid-line spans across 16 views, 64.62% were one or two pixels long. Only 23.00% of shaded SIMD groups used all four lanes. The [strip experiment](#strip-experiment) did not yield a repeatable CPU-time saving. Later renderer changes include [thin line clipping](../thin-line-clipping.md). Reprofile before using these counts to choose a change for the current renderer.

## CPU profile

Renderer 3064bac, pinned VM b8ac6409, Rust 1.100 wasm profile with simd128, Node 26.13.0 on Apple arm64. Sample interval requested from V8 was 150 µs. Each column reports the median share across three processes. Each process replayed two independent renderer instances on 16 cached z14 tiles, first visits followed by revisits. Three warmups precede ten measured rounds. The denominator includes only samples with renderer_render under the corresponding JS visit marker. It excludes needs, provide, input copies and RGBA checks.

| Named optimized build | First | Revisit |
|---|---:|---:|
| Total samples across processes | 27,587 | 22,062 |
| Line rendering including callees | 70.26% | 74.15% |
| Solid line SIMD row callback, self | 21.13% | 26.37% |
| Bytecode::run, self across all layers | 1.59% | 0.95% |

Line rendering ranged from 70.13% to 72.01% initially and 72.96% to 75.00% on revisits. The callback is a subset of Line. Bytecode::run does not include every VM operation. The named build retains symbols and its code section differs from the stripped baseline. All three profiling builds matched the baseline's requests and RGBA in separate paired replays.

### Inside solid line triangles

The diagnostic build keeps selected Rust functions separate. Turning off V8 Wasm inlining additionally exposes Line::shade. These numbers describe the diagnostic build and can shift with optimization. Percentages use the entire render call as denominator. The total includes all rows below it. Independently computed medians need not sum exactly.

| Diagnostic build, --no-wasm-inlining | First | Revisit |
|---|---:|---:|
| Solid line triangle path, inclusive | 45.89% | 58.24% |
| Scan conversion, including narrow masks | 15.89% | 20.82% |
| Row callback excluding shader and blend | 13.22% | 16.67% |
| Four-pixel blend | 6.63% | 8.01% |
| Triangle setup | 4.09% | 5.00% |
| Line shader | 2.25% | 2.92% |
| Other triangle work | 2.97% | 3.77% |

The row callback covers clipping, masking, interpolating values and dispatching pixel operations. Narrow mask generation alone accounted for 3.01% and 3.93%. With default V8 inlining on the same diagnostic build, the overall solid triangle path was 46.29% and 57.59%.

## Independent work counts

A separate counter build recorded one measured round. Both visits had identical counts per tile. The totals below cover one pass over 16 views. The instrumentation only runs inside the solid line SIMD triangle path.

- 217,822 triangles entered, 189,053 passed setup, 176,495 emitted spans. Of the accepted bounding boxes, 60.51% were at most four pixels wide.
- Span lengths of 1, 2, 3 and 4+ pixels accounted for 37.29%, 27.33%, 15.03% and 20.34%.
- 54 groups were fully masked. The 1,186,135 remaining groups had 2,662,050 active lanes out of 4,744,540 after visibility tests (56.11%). This counts coverage before shader alpha. The four scalar tail pixels are excluded.
- 40,945 groups used the uniform fill and 1,145,190 used blending. Only 48,849 blended groups had alpha exactly one in all active lanes. Frequency alone cannot establish the speedup from a shortcut.

## Strip experiment

The [candidate](strip.patch) reuses screen vertices along a solid line strip and builds SIMD constants once per feature. Projection breaks still take the generic path. The raw module grew from 3,433,779 to 3,434,999 bytes. At gzip level 4 without timestamps it grew by 733 bytes.

Exploratory wall-clock savings of 1.37% on first visits and 1.81% on revisits overlapped other host activity. We repeated the comparison with thread CPU time after fixture checks finished. Each of four processes ran three warmups and seven measured rounds. Within each round both arms visited the same 16 views in alternating order. We also ran the same protocol with two baseline instances.

| Phase | Candidate saving | Baseline against itself |
|---|---:|---:|
| First render | −0.43% | +1.26% |
| Revisit render | −0.19% | −0.06% |
| First total | −0.58% | +0.24% |
| Revisit total | −0.28% | −0.05% |

For each round we average each arm over the 16 views and calculate `100 × (1 − candidate / baseline)`. Each cell is the median of the 28 paired percentages. Total includes needs, provide and render calls. Request order and every RGBA byte are checked outside the timed region. First-render savings ranged from −4.52% to +0.87% across processes.

## Reproduction

The original local renderer revision `3064bac` included unpublished intermediate changes. The [runner](run.sh) reconstructs its build inputs from public commit [b5ce9bd](https://github.com/MIERUNE/ml2drender/commit/b5ce9bd7ce1e47d7e3b1ab5aa121ac1e29e62335) and [baseline.patch](baseline.patch) in a new temporary directory. The patch captures the exact versions of six source files at measurement time, including projection, paint and native line traversal changes. The Wasm comparison changes only the two files in `strip.patch`. The production renderer stays unchanged.

Use a full checkout, cached Cargo dependencies for this revision, Rust 1.100 with the wasm32-unknown-unknown target, Node 26 and Python 3. The V8 symbol filters depend on this toolchain. The offline fixture contains the following files under `SNAPSHOT`.

- `styles/americana.json` with SHA-256 `00d3c2602a5cd452838eb17bd0c562a46591798075bfa17ce12f921a6711180e`
- `cache/` with the sprite JSON and PNG, glyph PBFs, OpenMapTiles TileJSON and MVT data. Use the full request URL as the filename, replacing every slash with `%2F`. The replay centers 512-pixel views on z14 tiles x=8799–8806 at y=5377 and x=14549–14556 at y=6452.

```sh
export SNAPSHOT=/absolute/path/to/snapshot
sh docs/measurements/wasm-lines/run.sh check
sh docs/measurements/wasm-lines/run.sh profile
sh docs/measurements/wasm-lines/run.sh timing
```

`check` compares the baseline and instrumented builds, then checks all 32 rows against [expected.csv](expected.csv). Each row starts with visit (0 first, 1 revisit), x and y, followed by the 23 counters indexed in [counts.patch](counts.patch). `profile` adds the named and split builds, checks their outputs and summarizes nine V8 profiles. `timing` runs the strip and baseline comparisons independently. The runner prints the directory containing the raw results.
