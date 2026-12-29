---
type: Measurement
title: "Memory retained by symbol and fill buckets"
status: stable
---

# Memory retained by symbol and fill buckets

A glyph quad can recover its full texture rectangle and SDF flag from the texture it already owns. This reduces a Wasm quad from 64 to 32 bytes. Each symbol slice adds one word to locate any extra icon data. Stretched icons keep the individual rectangles, fixed offsets and minimum scales of their patches. Ordinary glyphs allocate no patch storage.

A solid Mercator fill can scan the same outline on subsequent draws. It uses scratch space for the triangle indices that produce that outline. A later pattern or triangle fallback may have to triangulate the polygon once more, then it caches the indices. Projected meshes keep their existing triangulation. The tile cache limits and output reservation are unchanged.

For projected fills, subdivision now checks the edge length before looking up its midpoint. Above the maximum step both triangles must split the edge. Below that limit an edge at or below the minimum step stays whole. Only intermediate lengths need a cached decision. Splits still share their midpoint, so the adjoining triangles use the same vertex.

## Results

Compared with `1387a0c` using Node 26.13.0, macOS arm64, Rust 1.100.1 and Wasm SIMD. Each run creates one renderer per style with `cache: {ttlMs: Infinity}` and draws the 340 XYZ tiles over the four z14 fixture tiles through z17. Peak Wasm linear memory in MiB includes allocator slack and excludes host memory. The default order visits rows from top to bottom at each zoom, starting at z14.

| CSS tile | DPR | CSS margin | Order | Bright before | Bright after | Basic before | Basic after |
| ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 256 | 1 | 0 | Default | 16.1250 | 13.5625 | 8.3750 | 7.8125 |
| 512 | 1 | 0 | Default | 16.9375 | 14.6875 | 9.1875 | 8.6250 |
| 1024 | 1 | 0 | Default | 18.1875 | 16.9375 | 15.4375 | 14.3750 |
| 256 | 2 | 0 | Default | 16.1250 | 13.8750 | 8.9375 | 8.6875 |
| 512 | 2 | 0 | Default | 20.0000 | 18.6875 | 13.6250 | 13.4375 |
| 256 | 2 | 64 | Default | 13.2500 | 11.1875 | 6.7500 | 6.5000 |
| 512 | 2 | 64 | Default | 18.4375 | 16.3750 | 11.7500 | 11.5000 |
| 512 | 1 | 0 | Reverse | 14.5625 | 12.5000 | 9.1875 | 8.6250 |
| 512 | 2 | 64 | Reverse | 18.5625 | 17.1875 | 12.8750 | 12.8750 |
| 512 | 1 | 0 | Center first | 17.2500 | 14.8750 | 9.1875 | 8.6875 |
| 512 | 2 | 64 | Center first | 19.5000 | 16.6875 | 13.6250 | 13.2500 |
| 512 | 1 | 0 | Alternating rows | 17.0625 | 14.6250 | 9.3125 | 8.8125 |
| 512 | 2 | 64 | Alternating rows | 18.6875 | 16.5625 | 11.5625 | 11.3750 |
| 512 | 1 | 0 | Round trip | 17.2500 | 14.6875 | 9.1875 | 8.6250 |
| 512 | 2 | 64 | Round trip | 18.7500 | 16.5625 | 12.1875 | 11.9375 |

Peak memory decreased in 29 cases and stayed flat in one. All 11,560 pairs of RGBA buffers matched byte for byte. At 512 CSS pixels, DPR 1, default order, the median paired change in CPU time was −1.5% for Bright and +1.2% for Basic over nine runs. The benchmark classified both as inconclusive.

## Globe fill construction

The first revision (`3de3b8f`) exceeded the CI time threshold twice in `globe translucent fills z1` (+14.2% and +18.2%). This case rebuilds tiles on a warm renderer. Local timing was less conclusive, so the follow-up targets redundant edge lookups during mesh construction.

With the three builds interleaved over 65 rounds, the revised code took 2.7 ms versus 3.8 ms on `1387a0c` and 3.9 ms on `3de3b8f`. The median paired change was −29.6% against the base and −31.5% against the first revision. The revised code was faster in all 65 pairs against each. The reuse case changed by −0.3% against the base. All compared images matched. Peak linear memory stayed at 6.5 MiB for this four-case run.

## Reproduction

Build the base and candidate in separate checkouts using `cargo build --locked -p ml2drender-wasm --profile wasm --target wasm32-unknown-unknown`. Set `base` and `candidate` to the paths of the resulting Wasm files. Run from the candidate checkout with the render fixtures and TypeScript installed.

```sh
node scripts/bench.ts "main=.:$base" "compact=.:$candidate" \
  --paired --thread-cpu --samples 9 --retry-samples 0 --filter '340 XYZ' --report-only
node scripts/compare-wasm.ts "$base" "$candidate"
```

For the Globe comparison, also build `3de3b8f` and set `first` to that Wasm file.

```sh
node scripts/bench.ts "base=.:$base" "pre=.:$first" "new=.:$candidate" \
  --paired --thread-cpu --samples 65 --retry-samples 0 --report-only \
  --filter 'globe translucent fills z1|globe world pole'
```

For the other rows, set `tileSize`, `pixelRatio` and `margin` in `grid` in `scripts/bench.ts`. Change the `tiles` array in `pyramid` before returning the series. Reverse order reverses the entire array. Center first sorts each zoom by squared distance to the grid center, preserving the original order on ties. Alternating rows reverse the x order for odd y. A round trip appends the reversed array to the original for 680 draws on the same renderer, including both visits to the turnaround tile.

For exact peaks and pixel comparisons, retain one renderer per build, alternate calls to `renderTile` for each coordinate, compare the two output buffers and record the maximum `memory.buffer.byteLength / 1048576` of each Wasm instance. The benchmark prints peaks rounded to one decimal.
