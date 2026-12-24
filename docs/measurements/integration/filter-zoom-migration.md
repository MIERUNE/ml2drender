---
type: Measurement
title: "Filter zoom migration, 2026-12-17"
status: stable
---

# Filter zoom migration, 2026-12-17

The renderer switched from dedicated evaluators to general scans. These runs check that the renderer selected the right zoom interval and produced the same pixels. For current API usage, see [configuring a layer scan](https://github.com/MIERUNE/ml-style-vm/blob/833b0280710a728a5d7ed1e4e47be3052ca1dd3f/docs/usage.md#configure-a-layer-scan).

## Native rendering

The native release comparison used one renderer per run and 235 Tokyo tiles at 512 × 512 pixels in zoom order from z6 through z16. The OpenFreeMap cache lacked 20 resource requests in every run. Each cell is the median total time in milliseconds spent in `render()` across three runs with rotating order. The three columns use the same style compiler and compare the dedicated renderer paths, general scans with a z0 plan, and general scans with interval selection. The renderer revisions for the latter two are 4291666 and 869a5ba.

| Workload | Dedicated | Fixed z0 | Shared intervals |
| --- | ---: | ---: | ---: |
| Eight transportation filters with a z10 step | 381.16 | 373.50 | 386.43 |
| Bright with data-driven road width, opacity and color | 2043.13 | 1982.18 | 2024.78 |
| Bright | 2051.46 | 2035.11 | 2033.97 |

The running RGBA digest matched at every tile. In the first workload the z0 plan was out of range for 117,840 of 118,080 filter decisions. A separate instrumented run checked that every scan covered the requested zoom after the change. This fixes selection of the compiled program. The timings do not establish a speedup. They exclude style loading and resource provision.

## WebAssembly rendering

The Node.js comparison used SIMD128 builds, the same 235 Tokyo views and one warm-up followed by four measured runs per style in alternating order. Each run had 22 missing resource requests. The digest of all RGBA frames matched across builds and runs for each style. The table gives median total time in milliseconds inside `renderer_render`.

| Style | Dedicated | General scans (ml2drender 1df56b8, ml-style-vm 2f16403) |
| --- | ---: | ---: |
| Bright | 2153.08 | 2130.17 |
| Liberty | 1453.08 | 1443.64 |
| Positron | 1503.31 | 1507.62 |

The small timing differences do not establish a speedup. The renderer module grew from 3,274,692 to 3,379,030 bytes before compression and from 1,191,518 to 1,226,692 bytes with gzip level 9. This comparison includes the full migration. Neither build used wasm-opt.
