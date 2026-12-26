# Local Worker replay

The initial Worker at `67c39b0` completed one run of `ROUNDS=20 pnpm bench:workers` on macOS arm64 with Node 26.13.0, Wrangler 4.174.0 and the Wasm build from `f2eb994`. The [offline setup](README.md#offline-experiments) used generated data, 512 CSS pixel tiles at alternating pixel ratios, and delays of 5 ms for MVT, 15 ms for DEM, 25 ms for glyphs and 2 ms for sprites. Each row covers 20 groups of the indicated size. All 2,080 responses succeeded.

## Results

Times are client milliseconds. The first and last columns for completion are medians across groups. Requests and bytes are upstream totals across the row. Glyph wait is the percentage of requests that went to the upstream for glyphs.

| Cache | Overlap | Glyphs | Concurrent | p50 | p95 | Mean | First done | All done | Glyph wait | Requests | Bytes |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| off | 0 | range | 1 | 66.23 | 73.18 | 62.62 | 66.24 | 66.24 | 100% | 145 | 37425 |
| off | 0 | range | 4 | 81.53 | 100.42 | 82.84 | 55.85 | 98.94 | 100% | 580 | 149700 |
| off | 0 | range | 8 | 143.29 | 217.04 | 131.7 | 56.89 | 148.85 | 100% | 1160 | 299400 |
| off | 0 | batch | 1 | 63.65 | 74.11 | 64.96 | 63.66 | 63.66 | 100% | 125 | 37445 |
| off | 0 | batch | 4 | 83.18 | 104.03 | 82.34 | 56 | 99.8 | 100% | 500 | 149780 |
| off | 0 | batch | 8 | 141.41 | 145.72 | 121.09 | 54.75 | 145.14 | 100% | 1000 | 299560 |
| off | 1 | range | 1 | 46.51 | 48.46 | 45.23 | 46.51 | 46.51 | 100% | 145 | 37425 |
| off | 1 | range | 4 | 71.14 | 90.24 | 71.17 | 44.06 | 86.41 | 100% | 580 | 149700 |
| off | 1 | range | 8 | 130.9 | 137.11 | 107.74 | 45.83 | 134.84 | 100% | 1160 | 299400 |
| off | 1 | batch | 1 | 46.74 | 58.55 | 51.52 | 46.74 | 46.74 | 100% | 125 | 37445 |
| off | 1 | batch | 4 | 71.28 | 89.94 | 71.63 | 45.5 | 87.95 | 100% | 500 | 149780 |
| off | 1 | batch | 8 | 132.21 | 142.02 | 113.8 | 47.13 | 137.35 | 100% | 1000 | 299560 |
| on | 0 | range | 1 | 37.64 | 42.8 | 33.89 | 37.65 | 37.65 | 5% | 71 | 21058 |
| on | 0 | range | 4 | 52.54 | 70.51 | 52.93 | 26.79 | 68.82 | 0% | 260 | 80180 |
| on | 0 | range | 8 | 112.74 | 116.04 | 96.24 | 26.34 | 115.44 | 0% | 520 | 160360 |
| on | 0 | batch | 1 | 37.64 | 39.94 | 34.12 | 37.65 | 37.65 | 5% | 70 | 21059 |
| on | 0 | batch | 4 | 52.24 | 71.73 | 53.93 | 27.68 | 69.89 | 0% | 260 | 80180 |
| on | 0 | batch | 8 | 113.65 | 117.29 | 97.25 | 26.51 | 115.76 | 0% | 520 | 160360 |
| on | 1 | range | 1 | 37.72 | 41.23 | 33.15 | 37.72 | 37.72 | 5% | 71 | 21058 |
| on | 1 | range | 4 | 65.53 | 70.18 | 53.18 | 26.85 | 69.08 | 0% | 260 | 80180 |
| on | 1 | range | 8 | 113.26 | 117.24 | 97.05 | 26.86 | 115.8 | 0% | 520 | 160360 |
| on | 1 | batch | 1 | 37.33 | 39.12 | 33.1 | 37.33 | 37.33 | 5% | 70 | 21059 |
| on | 1 | batch | 4 | 50.17 | 70.42 | 53.28 | 26.99 | 69.02 | 0% | 260 | 80180 |
| on | 1 | batch | 8 | 112.83 | 119.62 | 96.49 | 26.38 | 115.31 | 0% | 520 | 160360 |

## Interpretation

With sharing disabled, the two-range label required two range fetches or one batch POST. For one concurrent draw the range median fell from 66.23 to 46.51 ms with overlap. Both approaches still requested glyphs on every draw. The first traced overlapping range draw started the glyph requests 10 ms after the Worker began. Base painting ran at 27–30 ms, inside the glyph wait.

With sharing enabled, only the first draw of each condition needed glyphs. Both densities were warm before the groups of four and eight. This fixture repeats the same label, so the near-perfect hit rate says little about real city tiles. One isolate handled the entire sequence in table order. Its first draw took 85.91 ms. The later rows include JIT and allocator history from earlier rows. Repeat the benchmark and vary the order before attributing small differences to a particular option.

Wasm linear memory reached 8.4375 MiB after 1,361 responses and stayed there through the remaining 719. The measurement excludes the JS heap and other runtime costs. The production bundle dry run reported 4,994.98 KiB uncompressed and 1,765.22 KiB gzip. No deployment was made.

## Reusing tile metadata and both sprite densities

A separate local replay compared the initial Worker with a 3 MiB sprite budget and short-lived reuse of public style and TileJSON responses. Both variants used independent workerd processes, shared renderer caches, overlapping range loads and the same Wasm build. A loopback server replayed a Liberty snapshot with Noto Sans Regular for all text and real z14 vector tiles from Tokyo, Berlin, New York and Seoul. The server set `Cache-Control: public, max-age=300` on the two documents. Delays below apply to each document separately. The snapshot is external to the repository. Run `METADATA_MS=15 ROUNDS=5 pnpm bench:workers` for a synthetic check of the same request sequence.

After warming all four cities at both pixel ratios, each single-image row covers 32 paired requests with alternating variant order. Concurrent rows give the median time to receive all images in ten paired groups, mixing both densities equally. Requests count upstream calls per group. All 128 timed single-image pairs matched byte for byte. All 480 concurrent images matched the individual PNGs. No timed draw needed glyphs.

| Delay per document | Draws | Before (ms) | After (ms) | Requests before → after |
| ---: | --- | ---: | ---: | ---: |
| 0 ms | 1× | 21.44 | 19.39 | 3 → 1 |
| 0 ms | 2× | 37.61 | 34.10 | 5 → 1 |
| 0 ms | 4 concurrent | 88.24 | 82.28 | 16 → 4 |
| 0 ms | 8 concurrent | 166.40 | 159.42 | 32 → 8 |
| 15 ms | 1× | 54.03 | 19.19 | 3 → 1 |
| 15 ms | 2× | 68.66 | 33.02 | 5 → 1 |
| 15 ms | 4 concurrent | 113.32 | 81.37 | 16 → 4 |
| 15 ms | 8 concurrent | 190.30 | 158.94 | 32 → 8 |

The decoded 1024 × 526 sprite sheet alone exceeded the former 2 MiB budget. Raising only that budget removed two requests per warm 2× tile and reduced the 2× median from 36.24 to 34.38 ms without added latency. The 1× median barely changed (20.90 to 21.02 ms).

Observed Wasm linear memory rose from 17.38 to 18.94 MiB in the single-image run. In the separate concurrent run it peaked at 23.75 and 18.69 MiB respectively. Allocator history and request overlap affect these values. They exclude JS document bytes. A cold Tokyo 1× draw still needed 79 upstream calls, including 74 glyph ranges. Real savings depend on upstream cache directives, latency and how many requests reach a warm isolate.
