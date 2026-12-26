---
type: Measurement
title: "Projected views during pans and overlapping requests"
status: stable
---

# Projected views during pans and overlapping requests

The ordinary Web Mercator camera can place MVT geometry in pixels with a scale, rotation and translation. A PROJJSON camera also builds an inverse mesh for coverage, derives curved tile masks and tests how much projected edges bend. Fills can require triangulation and subdivision before the renderer knows which polygons are on screen. The ordinary camera can postpone triangulation. Rendering EPSG:3857 through both paths helps separate that extra work from the choice of projection. The paths have different clipping and approximation rules.

## Berlin replay

We compared `3774ebd` with the reuse changes on macOS arm64, Rust 1.100.1 and Node 24.22.1. Bright v9 at z15 pans slightly across the intersection of four z14 Berlin vector tiles. The loader uses local fixtures, substitutes two missing fonts as in `scripts/bench.ts` and yields once per resource. This measures CPU work without network latency. A common zoom fixes the nominal scale at the equator. Ground coverage and visible features can differ across projections.

The table shows median milliseconds over 31 pairs after six warmup pairs, with order alternating. Percentages are medians of paired ratios. The last column gives a second process's paired result. LRU retains tiles and buckets. The four-view case drops tiles between batches and interleaves four requests on one renderer. Each run compared RGBA byte for byte between revisions for all 703 output pairs, including warmups. All matched.

| Camera | Size | Cache | Before (ms) | After (ms) | Change | Repeat |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Ordinary Web Mercator | 512 | LRU | 1.81 | 1.83 | +0.1% | −0.5% |
| Ordinary Web Mercator | 1024 | LRU | 5.08 | 5.01 | +0.4% | −1.3% |
| Projected EPSG:3857 | 512 | LRU | 3.34 | 2.55 | −24.6% | −25.2% |
| Projected EPSG:3857 | 1024 | LRU | 13.16 | 12.86 | −4.0% | −2.7% |
| LAEA Europe | 512 | LRU | 3.78 | 3.42 | −8.6% | −9.6% |
| LAEA Europe | 1024 | LRU | 12.69 | 12.29 | −2.9% | −4.4% |
| LCC Europe | 512 | LRU | 4.10 | 3.73 | −10.3% | −7.9% |
| LCC Europe | 1024 | LRU | 13.41 | 13.04 | −2.8% | −2.6% |
| Equal Earth | 512 | LRU | 5.50 | 3.95 | −20.4% | −21.0% |
| Equal Earth | 1024 | LRU | 16.45 | 15.86 | −3.4% | −3.1% |
| LAEA Europe | 1024 | None | 21.48 | 20.95 | −2.0% | −1.2% |
| LAEA Europe, four views | 1024 | None | 76.09 | 72.07 | −5.2% | −5.7% |

In a separate timing probe on the baseline, setting up one changed 1024 px LAEA camera took about 0.55 ms. Most of the difference persists during drawing. Layer subsets share work, so their individual timings cannot be added. The next useful comparison is projected fill and line drawing with the same tile retention, clipping and antialiasing settings.

## What is reused

- The Wasm host holds one parsed projection per instance. A camera also remembers its grid's zoom-zero scale. In the second run, 1,000 LAEA calls to `project` took 21.278 → 0.129 ms and `unproject` took 21.335 → 0.209 ms. The frame timings above already include the camera call. Bulk coordinate throughput does not predict frame speed.
- For identical PROJJSON, cameras share the projection, latitude cache and up to eight 25 × 25 tile grids (about 78 KiB). The renderer still tests flatness and fits the screen-space transform for the current view. Adjacent interior cells with one owner emit a single span per row. Boundary cells retain individual tests.
- The inverse mesh moves into shared storage without copying the nodes. While requests overlap, the renderer may retain three displaced views with less than 1 MiB total of nodes and PROJJSON. It excludes empty views, incomplete coverage and large edge caches. The last request releases inactive views.
- Wasm linear memory in the four-view case went from 16.625 to 14 MiB. The largest increase across the single-view cases was 0.1875 MiB. These are allocated Wasm pages, excluding JS and host memory. The module grew by 3,561 bytes with `gzip -9n`.
- A separate trial deferred triangulation when a flat polygon's bounding diagonal guaranteed that no edge needed subdivision. Gains were small and allocated memory grew from 17.1875 to 21 MiB on 1024 px LAEA and Equal Earth with LRU. This trial is excluded.

## Reproduction

Use two checkouts with the same Rust and Node versions and the render fixtures available in the candidate checkout. Build each from its own workspace root with the same Wasm flags.

```sh
cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm
gzip -9nc target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm | wc -c
```

From the candidate checkout run the following twice, pointing to the baseline checkout.

```sh
node scripts/bench-projected.ts ../baseline 31
node scripts/bench.ts base=../baseline head=. --filter 'LAEA|Conus Albers' --samples 5 --paired
```

The second command checks the existing fixed-camera workloads, including a raster case. All three images matched in the five-pair check. The Conus Albers timing was inconclusive.
