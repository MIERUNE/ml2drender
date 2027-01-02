---
type: Measurement
title: Direct scan conversion of ordered quadrilaterals
status: stable
---

# Direct scan conversion of ordered quadrilaterals

The baseline is `dbbde814`, which includes the single-buffer sweep in #636.
The earlier experiment with a separate list of active edges is not part of
this comparison.

## Why this shape

[Michael Abrash, chapter 38](https://www.phatcode.net/res/224/files/html/ch38/38-01.html)
and [OpenCV's FillConvexPoly](https://github.com/opencv/opencv/blob/4.x/modules/imgproc/src/drawing.cpp#L1093-L1168)
describe walking the two sides from the top of a polygon. [Fatahalian et al.,
HPG 2009](https://graphics.stanford.edu/papers/mprast/) also study treating
small quadrilaterals as single primitives. Their GPU workload and sample tests
differ from the ones here.

The existing fill path already cancels internal triangle edges. The new
scan handles a directed four-edge ring when opposite vertices bound its
vertical range. Each side has one intermediate vertex and switches at
most once. This skips construction and sorting of the edge table. The
existing guard for uncertain pixel centers runs first. Endpoints retain the
original rounding and inclusion rules. Other outlines use the general sweep.

A second variant also specializes outline construction. For four small
integer vertices, four strict turns of the same sign give the winding
directly. Other quadrilaterals still need the short-ring checks. Both
variants are compared to the same baseline in separate runs.

## Isolated scan

Replay the previously captured clips, vertices and directed outlines from
eight Tokyo tiles. These captures predate #636. They isolate scan conversion
from changes in the selection of shapes for the scan. Both versions run in
one optimized Rust executable, with a checksum callback instead of pixel
writes. Compare all emitted tuples of row, start, end and draw count.

| DPR | Direct scans / calls | Matching spans | Time change | Faster batches |
| --- | ---: | ---: | ---: | ---: |
| 1 | 101,778 / 138,331 | 484,394 | -12.29% | 31/31 |
| 2 | 101,399 / 137,771 | 1,007,503 | -8.78% | 30/31 |
| 4 | 101,228 / 137,518 | 2,036,967 | -5.82% | 29/31 |

The unit test covers 8,192 combinations of vertex heights and winding order
against the general sweep. Separate differential runs compared 200,000
random quadrilaterals for scan conversion and 393,216 open or closed ring
inputs for outline construction.

## End-to-end static rendering

- OpenFreeMap Bright, OpenStreetMap data, planet snapshot `20261227_080001_pt`.
  Tile cases use 512 CSS pixels at z14. The x/y pairs are 14552/6451,
  14553/6450, 14549/6451, 14549/6452, 14553/6454, 14554/6449, 14552/6450
  and 14553/6451. Fill retains the background and fill layers. Map uses
  the entire style.
- Large views cover a four-by-four block of z14 tiles centered on the
  14553/6451 tile corner. Render at DPR 1 with zoom 14 for the 2048 square
  and zoom 15 for the 4096 square. Lay out labels across the whole image.
- macOS arm64, Rust 1.100.1, native and simd128 Wasm profiles. Render from
  in-memory resources through RGBA with a fresh renderer per image. No image
  encoding. Native elapsed time uses both versions linked into the same
  process. Node 26.13.0 measures thread CPU time with two Wasm modules.
- Each input runs in ABBA or BAAB order after an untimed batch checking
  pixel equality. Alternate the starting version and rotate tile order.
  Each batch averages both samples per version over eight tiles or one
  large view. Additional Wasm map runs reverse the load and execution order
  at DPR 1 and 2, plus DPR 3 for the combined variant. Pool those batches.
  Negative median paired changes are faster. Counts show faster batches
  over all measured batches.

| Case | Wasm scan | Wasm both | Native scan | Native both |
| --- | ---: | ---: | ---: | ---: |
| map DPR 1 | -1.19% (18/20) | -1.46% (20/20) | -1.42% (9/11) | -1.65% (11/11) |
| map DPR 2 | -0.61% (18/20) | -0.52% (15/20) | -1.23% (10/11) | -1.15% (7/11) |
| map DPR 3 | +1.20% (1/7) | -0.49% (10/14) | -0.41% (5/7) | -0.71% (5/7) |
| map 2048 × 2048 | -0.51% (4/7) | -2.30% (5/5) | -1.57% (7/7) | -2.11% (5/5) |
| map 4096 × 4096 | -0.91% (5/7) | -2.24% (5/5) | -1.48% (6/7) | -1.67% (5/5) |
| fill DPR 1 | -2.30% (9/9) | -4.26% (9/9) | -3.48% (9/9) | -5.47% (9/9) |
| fill DPR 2 | -1.94% (9/9) | -2.79% (9/9) | -2.91% (7/9) | -2.69% (9/9) |
| fill DPR 3 | -0.73% (5/7) | -1.68% (7/7) | -1.51% (6/7) | -2.77% (7/7) |

The Wasm scan variant was 1,539 bytes larger than the baseline after
gzip. The combined variant added 1,871 bytes relative to the baseline.
All 50 images per variant and backend matched their baseline byte for byte.

## Isolating the outline change

A further Node run uses the direct scan variant as A and the combined
variant as B. This tests the incremental change in full maps and fills separately
from the independent baseline comparisons above.

| Case | Paired time change | Faster batches |
| --- | ---: | ---: |
| map DPR 1 | -0.04% | 6/9 |
| map DPR 2 | -0.10% | 5/9 |
| map DPR 3 | -0.53% | 4/7 |
| map 2048 × 2048 | -1.79% | 4/5 |
| map 4096 × 4096 | +0.00% | 2/5 |
| fill DPR 1 | -1.92% | 7/7 |
| fill DPR 2 | -0.47% | 7/7 |

[Paired times](tokyo-quad-scan.csv) give ms per image averaged over a
batch. Columns a1 and b1 are the first pair of samples, a2 and b2 the
second. Each variant has its own baseline samples.

The direct comparison shows a repeatable benefit in fill-only tiles.
The additional benefit for a full map at DPR 1 and 2 is too small to
separate from noise. The two large-image sizes have only five paired
samples each in the combined run. All data comes from one city and one
style. This experiment does not establish a speedup on other workloads.
